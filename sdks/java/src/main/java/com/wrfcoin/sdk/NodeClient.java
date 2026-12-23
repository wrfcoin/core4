package com.wrfcoin.sdk;

import java.net.URI;
import java.net.URISyntaxException;
import java.util.Locale;
import java.util.Set;
import org.apache.hc.client5.http.impl.classic.HttpClients;

/** Makes an {@link ApiClient} for one node. */
public final class NodeClient {
    private static final Set<String> THIS_COMPUTER = Set.of("localhost", "127.0.0.1", "[::1]");

    private NodeClient() {
    }

    /**
     * A client that asks this node only: it follows no redirect to another server.
     *
     * @param baseUrl the node's http or https address, without user name, password, query or fragment
     * @param token   the operator's token for this node, or null. With a token, plain http is refused
     *                unless the node runs on this computer.
     * @throws IllegalArgumentException when either is refused; the message does not repeat them
     */
    public static ApiClient create(String baseUrl, String token) {
        URI url = parse(baseUrl);
        if (token != null) {
            if (!token.matches("[\\x21-\\x7e]+")) {
                throw new IllegalArgumentException(
                    "The token must be plain characters with no spaces or line breaks");
            }
            if (url.getScheme().equalsIgnoreCase("http")
                && !THIS_COMPUTER.contains(url.getHost().toLowerCase(Locale.ROOT))) {
                throw new IllegalArgumentException(
                    "Refusing to send a token over plain http to another machine; use https or an SSH tunnel");
            }
        }
        ApiClient client = new ApiClient(HttpClients.custom().disableRedirectHandling().build());
        client.setBasePath(url.toString().replaceAll("/+$", ""));
        return token == null ? client : client.setBearerToken(token);
    }

    private static URI parse(String baseUrl) {
        URI url = null;
        try {
            url = new URI(baseUrl);
        } catch (URISyntaxException refused) {
            // Refused below. The exception quotes the address, which may hold a password.
        }
        if (url == null || url.getHost() == null || url.getScheme() == null
            || !Set.of("http", "https").contains(url.getScheme().toLowerCase(Locale.ROOT))) {
            throw new IllegalArgumentException("The node address must be an http or https URL");
        }
        if (url.getRawUserInfo() != null) {
            throw new IllegalArgumentException("The node address must not contain a user name or password");
        }
        if (url.getRawQuery() != null || url.getRawFragment() != null) {
            throw new IllegalArgumentException("The node address must not contain a query or fragment");
        }
        return url;
    }
}
