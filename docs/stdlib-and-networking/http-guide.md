# HTTP

## A client

```adesh no-run
import HTTP;

let reply = HTTP.get("https://example.org");
print(reply.status, reply.ok);
print(reply.text());

HTTP.post("https://example.org/items", "{\"name\":\"lamp\"}");
```

This works in the interpreter and the JITs. In executables, use `std:http` below.

## Client and server on every engine

`std:http` works the same in the interpreter, both JITs and executables. This program
starts a server on a free port and talks to it:

```adesh
import "std:http" as http;

async fn main() {
    let router = http.server_new();
    http.server_route_text(router, "GET /", 200, "Hello");
    http.server_route_echo(router, "POST", "/echo");

    let server = http.server_start(router, "127.0.0.1:0");
    let address = "http://127.0.0.1:" + http.server_port(server);

    let home = await http.get(address + "/");
    let echo = await http.post(address + "/echo", "ping");
    print(http.response_status(home), http.response_body(home));
    print(http.response_body(echo));

    http.response_close(home);
    http.response_close(echo);
    http.server_shutdown(server);
}
main();
```

```text output
200 Hello
POST /echo ping
```

It also has timeouts, streaming, connection pools, TLS, HTTP/2 (`h2_*`) and HTTP/3
(`h3_*`). Programs for each are in
[`examples/phase-21-networking`](../../examples/phase-21-networking).

## Routes as functions

`HTTP.Router` calls your functions, and `HTTP.TestClient` tests them without a network:

```adesh
import HTTP;

let app = HTTP.Router();
app.get("/hello", fn(req, res) { return res.text("Hello"); });
app.post("/items", fn(req, res) { return res.json("{\"created\":true}"); });

let client = HTTP.TestClient(app);
print(client.get("/hello").text());
print(client.post("/items", "{}").text());
print(client.get("/missing").status);
```

```text output
Hello
{"created":true}
404
```

In v0.4.0, `HTTP.Server(address, app).listen(...)` fails to start, so serve with
`std:http` until that is fixed.
