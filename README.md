# xmip-core-logic-http-api

The `http-api` logic technology, a technology of
[xmip-core-logic](https://github.com/xmip-io/xmip-core-logic): a method and a path: an OpenAPI document names each as an operationId and yields path parameters; a result is 200 with its body, a fault its status with a problem body.

Without an OpenAPI document, the operation is named by what arrived, `GET
/orders/42`; with one, a path template such as `/orders/{id}` yields `id` as
a parameter. The arguments are the JSON (JavaScript Object Notation) body,
and path and query values are parameters.

## Verification

The included workflow is manual-only and calls the versioned shared workflow at
`xmip-io/.github@v1`.
