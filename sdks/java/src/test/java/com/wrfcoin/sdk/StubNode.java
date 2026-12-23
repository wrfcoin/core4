package com.wrfcoin.sdk;

import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;
import java.io.IOException;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;

/** A local HTTP server that gives one prepared answer and keeps the last request. */
final class StubNode implements AutoCloseable {
    private final HttpServer server;
    private volatile int status;
    private volatile byte[] answer = new byte[0];
    private volatile String location;
    volatile String method;
    volatile String uri;
    volatile String authorization;
    volatile String body;

    StubNode() throws IOException {
        server = HttpServer.create(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0), 0);
        server.createContext("/", this::handle);
        server.start();
    }

    void answer(int status, String json) {
        this.status = status;
        this.answer = json.getBytes(StandardCharsets.UTF_8);
        location = method = uri = authorization = body = null;
    }

    /** Answers with a redirect to the same path on `other`, called by the name `host`. */
    void redirect(int status, String host, StubNode other) {
        answer(status, "{}");
        location = "http://" + host + ":" + other.server.getAddress().getPort();
    }

    /** A client for this stub; `token` may be null. */
    ApiClient client(String token) {
        return client(new ApiClient(), token);
    }

    ApiClient client(ApiClient client, String token) {
        client.setBasePath("http://" + server.getAddress().getHostString() + ":" + server.getAddress().getPort());
        return token == null ? client : client.setBearerToken(token);
    }

    private void handle(HttpExchange exchange) throws IOException {
        try {
            method = exchange.getRequestMethod();
            uri = exchange.getRequestURI().toString();
            authorization = exchange.getRequestHeaders().getFirst("Authorization");
            body = new String(exchange.getRequestBody().readAllBytes(), StandardCharsets.UTF_8);
            exchange.getResponseHeaders().set("Content-Type", "application/json");
            if (location != null) {
                exchange.getResponseHeaders().set("Location", location + uri);
            }
            exchange.sendResponseHeaders(status, answer.length);
            exchange.getResponseBody().write(answer);
        } finally {
            exchange.close();
        }
    }

    @Override
    public void close() {
        server.stop(0);
    }
}
