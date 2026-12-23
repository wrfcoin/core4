package com.wrfcoin.sdk;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import java.nio.file.Path;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;

/** The addresses and tokens every developer kit must accept or refuse. */
class NodeClientTest {
    private static final String TOKEN = "mock-token";
    private static JsonNode cases;

    @BeforeAll
    static void read() throws Exception {
        cases = new ObjectMapper().readTree(Path.of("../../contract-fixtures/node-kit-cases.json").toFile());
    }

    /** The cases of one list; an empty or missing list would test nothing. */
    private static JsonNode list(String group, String name) {
        JsonNode list = cases.path(group).path(name);
        assertTrue(list.size() > 0, group + "." + name);
        return list;
    }

    private static void refused(String url, String token, String secret) {
        IllegalArgumentException error =
            assertThrows(IllegalArgumentException.class, () -> NodeClient.create(url, token), url);
        assertFalse(error.toString().contains(secret), "the message repeats what was refused");
    }

    @Test
    void aTokenGoesOnlyToThisComputerOrOverHttps() {
        for (JsonNode url : list("base_urls", "accepted_with_token")) {
            String base = NodeClient.create(url.asText(), TOKEN).getBasePath();
            assertEquals(url.asText().replaceAll("/$", ""), base);
        }
        for (JsonNode url : list("base_urls", "refused_with_token")) {
            refused(url.asText(), TOKEN, TOKEN);
            NodeClient.create(url.asText(), null);
        }
    }

    @Test
    void anUnclearAddressIsRefused() {
        for (JsonNode url : list("base_urls", "refused_always")) {
            refused(url.asText(), null, TOKEN);
        }
    }

    @Test
    void aUserNameOrPasswordInTheAddressIsRefusedAndNotRepeated() {
        JsonNode parts = cases.path("base_urls").path("login_parts");
        String scheme = parts.path("scheme").asText();
        String user = parts.path("user").asText();
        String word = parts.path("word").asText();
        String host = parts.path("host").asText();
        assertFalse(user.isEmpty() || word.isEmpty() || host.isEmpty());
        refused(scheme + user + "@" + host, null, user);
        refused(scheme + user + ":" + word + "@" + host, null, word);
        refused(scheme + user + ":" + word + " @" + host, null, word);
    }

    @Test
    void aTokenIsPlainCharacters() {
        for (JsonNode token : list("tokens", "accepted")) {
            NodeClient.create("https://node.example", token.asText());
        }
        for (JsonNode token : list("tokens", "refused")) {
            IllegalArgumentException error = assertThrows(
                IllegalArgumentException.class, () -> NodeClient.create("https://node.example", token.asText()));
            assertFalse(error.getMessage().contains("mock"));
        }
    }
}
