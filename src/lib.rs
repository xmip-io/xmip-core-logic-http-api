#![forbid(unsafe_code)]

//! The HTTP API logic technology — a technology of `xmip-core-logic`.
//!
//! A method and a path name the operation; the body, JSON, is the arguments;
//! path and query values are parameters. An `OpenAPI` document, when one is
//! bound, gives each method-and-path its `operationId` and the service its
//! title, and a path template such as `/orders/{id}` yields `id` as a
//! parameter. A parameter holds its value: percent-decoded as it is bound,
//! encoded as a request's path is filled with it, so a value names one
//! segment of the path and never another resource. Without one, the operation is named by what arrived:
//! `GET /orders/42`. A result goes back as `200` with its body; a fault as its
//! status with a JSON body naming it. This is what retired `xmip-core-webapi`
//! (ADR-0014 amendment 2026-08-26): the web API is this technology over the
//! `http` transport.

use codec::percent;
use contract::ContractId;
use logic::{
    Arrival, Fault, Header, Invocation, Logic, LogicError, OperationName, Outcome, Reply, Request,
};
use openapi::description::Description;
use serde_json::Value;
use stream::{BaseStream, XmipStream};
use xcore::XmipStreamId;

/// One operation an `OpenAPI` document declares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub method: String,
    pub template: String,
    pub operation_id: String,
}

/// The HTTP API technology, bare or bound to an `OpenAPI` document.
#[derive(Debug)]
pub struct HttpApi {
    service: String,
    routes: Vec<Route>,
}

impl HttpApi {
    /// Operations named by what arrives.
    #[must_use]
    pub fn new() -> Self {
        Self {
            service: String::new(),
            routes: Vec::new(),
        }
    }

    /// Operations named by an `OpenAPI` document: every operation the
    /// description declares with an `operationId`, and `info.title` as the
    /// service. The description is read by the `openapi` contract (ADR-0044).
    ///
    /// # Errors
    /// The document is not JSON.
    pub fn with_openapi(document: &str) -> Result<Self, LogicError> {
        let description =
            Description::parse(document).map_err(|error| LogicError::new(error.message))?;
        let routes = description
            .operations()
            .iter()
            .filter_map(|declared| {
                Some(Route {
                    method: declared.method.to_ascii_uppercase(),
                    template: declared.template.clone(),
                    operation_id: declared.operation_id.clone()?,
                })
            })
            .collect();
        Ok(Self {
            service: description.title().to_string(),
            routes,
        })
    }

    #[must_use]
    pub fn routes(&self) -> &[Route] {
        &self.routes
    }

    fn route_for(&self, method: &str, path: &str) -> Option<(&Route, Vec<Header>)> {
        self.routes
            .iter()
            .filter(|r| r.method.eq_ignore_ascii_case(method))
            .find_map(|r| bind(&r.template, path).map(|p| (r, p)))
    }
}

impl Default for HttpApi {
    fn default() -> Self {
        Self::new()
    }
}

/// Match `path` against `template`, yielding each `{name}` as a parameter,
/// its value percent-decoded.
fn bind(template: &str, path: &str) -> Option<Vec<Header>> {
    let mut wanted = template.trim_matches('/').split('/');
    let mut actual = path.trim_matches('/').split('/');
    let mut parameters = Vec::new();
    loop {
        match (wanted.next(), actual.next()) {
            (None, None) => return Some(parameters),
            (Some(segment), Some(value)) => match segment.strip_circumfix('{', '}') {
                Some(name) => parameters.push(Header::new(name, percent::decode(value))),
                None if segment == value => {}
                None => return None,
            },
            // One has more segments than the other.
            _ => return None,
        }
    }
}

fn split_query(target: &str) -> (&str, Vec<Header>) {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let parameters = percent::decode_pairs(query)
        .into_iter()
        .map(|(name, value)| Header::new(name, value))
        .collect();
    (path, parameters)
}

/// `template` with each parameter's `{name}` replaced by its value,
/// percent-encoded as one path segment, one parameter after another; the
/// placeholder is written into one buffer kept across them, and a path is
/// written again only where it holds it.
///
/// # Errors
/// A value that makes a segment `.` or `..`, which no encoding keeps from
/// naming another resource.
fn fill(template: &str, parameters: &[Header]) -> Result<String, LogicError> {
    let mut path = template.to_string();
    let mut placeholder = String::new();
    for parameter in parameters {
        placeholder.clear();
        placeholder.push('{');
        placeholder.push_str(&parameter.name);
        placeholder.push('}');
        if path.contains(placeholder.as_str()) {
            let value = percent::encode(&parameter.value, false);
            path = path.replace(placeholder.as_str(), &value);
        }
    }
    if percent::climbs(&path) {
        return Err(LogicError::new(format!(
            "{path} is not the path {template} names: a parameter is '.' or '..', which \
             names another resource"
        )));
    }
    Ok(path)
}

fn status_of(headers: &[Header]) -> Option<u16> {
    headers
        .iter()
        .find(|h| h.name == ":status")
        .and_then(|h| h.value.parse().ok())
}

impl Logic for HttpApi {
    fn technology(&self) -> &'static str {
        "http-api"
    }

    fn invocation(&self, arrival: &Arrival<'_>) -> Result<Invocation, LogicError> {
        let (path, mut parameters) = split_query(arrival.target);
        let operation = match self.route_for(arrival.method, path) {
            Some((route, bound)) => {
                parameters.extend(bound);
                OperationName::new(self.service.clone(), route.operation_id.clone())
            }
            None if self.routes.is_empty() => OperationName::new(
                "",
                format!("{} {path}", arrival.method.to_ascii_uppercase()),
            ),
            None => {
                return Err(LogicError::new(format!(
                    "{} {path} is not an operation the API declares",
                    arrival.method
                )));
            }
        };
        Ok(Invocation {
            operation,
            arguments: XmipStream::of(arrival.id, None, arrival.body.clone()),
            parameters,
            contract: Some(ContractId("json-schema".to_string())),
        })
    }

    fn reply(&self, _invocation: &Invocation, outcome: &Outcome) -> Result<Reply, LogicError> {
        Ok(match outcome {
            Outcome::Result(result) => Reply {
                trailers: Vec::new(),
                headers: vec![
                    Header::new(":status", "200"),
                    Header::new(
                        codec::header::CONTENT_TYPE,
                        result.media_type().unwrap_or(codec::mime::JSON),
                    ),
                ],
                body: result.base().clone(),
            },
            Outcome::Fault(fault) => {
                let status = fault.code.parse::<u16>().unwrap_or(500);
                let body = serde_json::json!({ "error": fault.code, "message": fault.message });
                Reply {
                    trailers: Vec::new(),
                    headers: vec![
                        Header::new(":status", status.to_string()),
                        Header::new(codec::header::CONTENT_TYPE, codec::mime::PROBLEM_JSON),
                    ],
                    body: BaseStream::new(
                        body.to_string().into_bytes(),
                        Some(codec::mime::PROBLEM_JSON.into()),
                    ),
                }
            }
        })
    }

    fn request(&self, invocation: &Invocation) -> Result<Request, LogicError> {
        let (method, target) = match self
            .routes
            .iter()
            .find(|r| r.operation_id == invocation.operation.name)
        {
            Some(route) => (
                route.method.clone(),
                fill(&route.template, &invocation.parameters)?,
            ),
            None => invocation
                .operation
                .name
                .split_once(' ')
                .map(|(m, p)| (m.to_string(), p.to_string()))
                .ok_or_else(|| {
                    LogicError::new(format!(
                        "{} is neither a declared operation nor METHOD /path",
                        invocation.operation.name
                    ))
                })?,
        };
        Ok(Request {
            target,
            method,
            headers: vec![Header::new(
                codec::header::CONTENT_TYPE,
                invocation
                    .arguments
                    .media_type()
                    .unwrap_or(codec::mime::JSON),
            )],
            body: invocation.arguments.base().clone(),
        })
    }

    fn outcome(
        &self,
        _invocation: &Invocation,
        reply: &Reply,
        id: XmipStreamId,
    ) -> Result<Outcome, LogicError> {
        let status =
            status_of(&reply.headers).ok_or_else(|| LogicError::new("the reply has no :status"))?;
        if (200..300).contains(&status) {
            return Ok(Outcome::Result(XmipStream::of(
                id,
                None,
                reply.body.clone(),
            )));
        }
        let message = serde_json::from_slice::<Value>(reply.body.load()?)
            .ok()
            .and_then(|json| Some(json.get("message")?.as_str()?.to_string()))
            .unwrap_or_else(|| format!("HTTP {status}"));
        Ok(Outcome::Fault(Fault {
            code: status.to_string(),
            message,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    const ID: XmipStreamId = XmipStreamId::new(1);

    fn base(text: &str) -> BaseStream {
        BaseStream::new(text.as_bytes().to_vec(), Some(codec::mime::JSON.into()))
    }

    fn json(text: &str) -> XmipStream {
        XmipStream::of(ID, None, base(text))
    }

    const OPENAPI: &str = r#"{"openapi":"3.1.0","info":{"title":"Orders"},"paths":{
      "/orders":{"post":{"operationId":"placeOrder"}},
      "/orders/{id}":{"get":{"operationId":"getOrder"},"delete":{"operationId":"cancelOrder"}}}}"#;

    const BOUND: &str = "the OpenAPI document should bind";
    const INVOKED: &str = "an arrival should name its operation";
    const REPLIED: &str = "an outcome should be written back";
    const ANSWERED: &str = "an answer should be read";

    #[test]
    fn a_bound_api_names_operations_and_binds_path_and_query() {
        let api = HttpApi::with_openapi(OPENAPI).expect(BOUND);
        assert_eq!(api.routes().len(), 3);
        let body = base("{}");
        let arrival = Arrival {
            id: ID,
            target: "/orders/42?expand=lines",
            method: "get",
            headers: &[],
            body: &body,
        };
        let invocation = api.invocation(&arrival).expect(INVOKED);
        assert_eq!(
            invocation.operation,
            OperationName::new("Orders", "getOrder")
        );
        assert!(invocation.parameters.contains(&Header::new("id", "42")));
        assert!(
            invocation
                .parameters
                .contains(&Header::new("expand", "lines"))
        );
        let unknown = Arrival {
            id: ID,
            target: "/customers",
            method: "GET",
            headers: &[],
            body: &body,
        };
        assert!(api.invocation(&unknown).is_err());
    }

    /// A value arrived in a path or a query names one segment of the path it
    /// fills, whatever it holds: open problem 348.
    #[test]
    fn a_value_fills_one_segment_of_the_path_and_never_climbs_out_of_it() {
        let api = HttpApi::with_openapi(OPENAPI).expect(BOUND);
        let body = base("");
        let filled = |target: &str| {
            let arrival = Arrival {
                id: ID,
                target,
                method: "GET",
                headers: &[],
                body: &body,
            };
            let invocation = api.invocation(&arrival).expect(INVOKED);
            api.request(&invocation).map(|request| request.target)
        };
        for (arrived, called) in [
            ("/orders/a%20b", "/orders/a%20b"),
            ("/orders/..%2F..%2Fadmin", "/orders/..%2F..%2Fadmin"),
            ("/orders/1%3Fall=1%23", "/orders/1%3Fall%3D1%23"),
            ("/orders/%7Bx%7D?x=/admin", "/orders/%7Bx%7D"),
        ] {
            assert_eq!(filled(arrived).expect(arrived), called);
        }
        for climbing in ["/orders/..", "/orders/%2E%2e", "/orders/."] {
            let refused = filled(climbing).expect_err(climbing);
            assert!(
                refused.to_string().contains("another resource"),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_bare_api_names_operations_by_what_arrived() {
        let body = base(r#"{"sku":"X"}"#);
        let arrival = Arrival {
            id: ID,
            target: "/orders",
            method: "post",
            headers: &[],
            body: &body,
        };
        let invocation = HttpApi::new().invocation(&arrival).expect(INVOKED);
        assert_eq!(invocation.operation.name, "POST /orders");
        assert_eq!(invocation.arguments.load(), body.load());
    }

    #[test]
    fn a_result_is_200_and_a_fault_is_its_status_with_a_problem_body() {
        let api = HttpApi::new();
        let invocation = Invocation {
            operation: OperationName::new("", "POST /orders"),
            arguments: json("{}"),
            parameters: vec![],
            contract: None,
        };
        let ok = api
            .reply(&invocation, &Outcome::Result(json(r#"{"id":42}"#)))
            .expect(REPLIED);
        assert!(ok.headers.contains(&Header::new(":status", "200")));
        let refused = api
            .reply(
                &invocation,
                &Outcome::Fault(Fault {
                    code: "404".into(),
                    message: "no such order".into(),
                }),
            )
            .expect(REPLIED);
        assert!(refused.headers.contains(&Header::new(":status", "404")));
        let body = refused
            .body
            .load()
            .expect("a Stream in memory should be held");
        let problem = std::str::from_utf8(body).expect("the problem body should be text");
        assert!(problem.contains("no such order"));
    }

    #[test]
    fn a_request_fills_the_template_and_an_outcome_reads_the_status() {
        let api = HttpApi::with_openapi(OPENAPI).expect(BOUND);
        let invocation = Invocation {
            operation: OperationName::new("Orders", "cancelOrder"),
            arguments: json(""),
            parameters: vec![Header::new("id", "42")],
            contract: None,
        };
        let request = api
            .request(&invocation)
            .expect("a declared operation should be written as a request");
        assert_eq!(
            (request.method.as_str(), request.target.as_str()),
            ("DELETE", "/orders/42")
        );
        let gone = Reply {
            trailers: Vec::new(),
            headers: vec![Header::new(":status", "204")],
            body: base(""),
        };
        assert_matches!(
            api.outcome(&invocation, &gone, ID).expect(ANSWERED),
            Outcome::Result(_)
        );
        let missing = Reply {
            trailers: Vec::new(),
            headers: vec![Header::new(":status", "404")],
            body: base(r#"{"message":"no such order"}"#),
        };
        match api.outcome(&invocation, &missing, ID).expect(ANSWERED) {
            Outcome::Fault(fault) => assert_eq!(
                fault,
                Fault {
                    code: "404".into(),
                    message: "no such order".into()
                }
            ),
            Outcome::Result(_) => panic!("expected a fault"),
        }
    }
}
