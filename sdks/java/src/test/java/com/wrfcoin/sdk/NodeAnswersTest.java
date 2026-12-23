package com.wrfcoin.sdk;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.fasterxml.jackson.databind.node.ObjectNode;
import com.wrfcoin.sdk.api.ContributorApi;
import com.wrfcoin.sdk.api.OperatorApi;
import com.wrfcoin.sdk.api.PublicApi;
import com.wrfcoin.sdk.api.ReaderApi;
import com.wrfcoin.sdk.model.AddressTransaction;
import com.wrfcoin.sdk.model.ContributionCommitRequest;
import com.wrfcoin.sdk.model.ContributionRevealRequest;
import com.wrfcoin.sdk.model.ContributionStatus;
import com.wrfcoin.sdk.model.ErrorEnvelope;
import com.wrfcoin.sdk.model.Health;
import com.wrfcoin.sdk.model.LegacyTransactionSubmitRequest;
import com.wrfcoin.sdk.model.NodeBondList;
import com.wrfcoin.sdk.model.Readiness;
import com.wrfcoin.sdk.model.StationRegistrationSubmitRequest;
import com.wrfcoin.sdk.model.TransactionAccepted;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;
import java.util.TreeSet;
import java.util.stream.Stream;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.DynamicTest;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.TestFactory;

/**
 * Replays every answer in contract-fixtures/launch-api-responses.json, which a Rust test captured
 * from the real node handlers, through the generated client.
 */
class NodeAnswersTest {
    private static final Path FIXTURE = Path.of("../../contract-fixtures/launch-api-responses.json");
    private static final ObjectMapper JSON = new ObjectMapper();
    private static final String TOKEN = "stub-token";
    private static final String HEX = "ab".repeat(32);

    private StubNode node;

    @BeforeEach
    void start() throws Exception {
        node = new StubNode();
    }

    @AfterEach
    void stop() {
        node.close();
    }

    private interface Call {
        Object with(ApiClient client, Captured captured) throws ApiException;
    }

    /** One captured call; `segment` and `query` read its address. */
    private static final class Captured {
        final JsonNode json;

        Captured(JsonNode json) {
            this.json = json;
        }

        String text(String field) {
            return json.get(field).asText();
        }

        String path() {
            return text("uri").split("\\?")[0];
        }

        String segment(int index) {
            return path().split("/")[index];
        }

        String query(String name) {
            String[] parts = text("uri").split("\\?");
            if (parts.length < 2) {
                return null;
            }
            for (String pair : parts[1].split("&")) {
                if (pair.startsWith(name + "=")) {
                    return pair.substring(name.length() + 1);
                }
            }
            return null;
        }

        Integer number(String name) {
            return query(name) == null ? null : Integer.valueOf(query(name));
        }
    }

    private static final Map<String, Call> CALLS = new TreeMap<>(Map.ofEntries(
        Map.entry("health", (c, x) -> new PublicApi(c).health()),
        Map.entry("readiness", (c, x) -> new PublicApi(c).readiness()),
        Map.entry("version", (c, x) -> new OperatorApi(c).version()),
        Map.entry("networkInfo", (c, x) -> new PublicApi(c).networkInfo()),
        Map.entry("listNetworkProducers", (c, x) -> new ReaderApi(c).listNetworkProducers(x.number("window"))),
        Map.entry("listNodeBonds", (c, x) -> new ReaderApi(c).listNodeBonds(x.number("limit"), x.query("after"))),
        Map.entry("listBlocks", (c, x) -> new PublicApi(c).listBlocks(x.number("limit"))),
        Map.entry("getBlock", (c, x) -> new PublicApi(c).getBlock(Long.valueOf(x.segment(3)))),
        Map.entry("oracleStatus", (c, x) -> new ReaderApi(c).oracleStatus()),
        Map.entry("stakeStatus", (c, x) -> new ReaderApi(c).stakeStatus(x.segment(3))),
        Map.entry("getAddress", (c, x) -> new ReaderApi(c).getAddress(x.segment(2))),
        Map.entry("listAddressTransactions",
            (c, x) -> new ReaderApi(c).listAddressTransactions(x.segment(2), null, null, null, null)),
        Map.entry("getStationRegistration", (c, x) -> new ReaderApi(c).getStationRegistration(x.segment(4))),
        Map.entry("listStationObservations",
            (c, x) -> new ReaderApi(c).listStationObservations(x.segment(3), null, null, x.number("limit"))),
        Map.entry("getCommitStatus", (c, x) -> new PublicApi(c).getCommitStatus(x.segment(3))),
        Map.entry("listContributionStatuses",
            (c, x) -> new ReaderApi(c).listContributionStatuses(x.number("limit"), null, null)),
        Map.entry("getTransactionStatus", (c, x) -> new ReaderApi(c).getTransactionStatus(x.segment(2))),
        Map.entry("forecastStatus", (c, x) -> new PublicApi(c).forecastStatus()),
        Map.entry("getForecastBucket", (c, x) -> new PublicApi(c).getForecastBucket(x.segment(4))),
        Map.entry("getForecastRecord", (c, x) -> new PublicApi(c).getForecastRecord(x.segment(4))),
        Map.entry("submitTransaction", (c, x) -> new ContributorApi(c).submitTransaction(transfer())),
        Map.entry("submitContributionCommit", (c, x) -> new ContributorApi(c).submitContributionCommit(
            new ContributionCommitRequest().contributor("contributor").stationId("station").commitHash(HEX))),
        Map.entry("submitContributionReveal", (c, x) -> new ContributorApi(c).submitContributionReveal(
            new ContributionRevealRequest().contributor("contributor").stationId("station").commitHash(HEX)
                .nonce("n").payload(Map.of("temperature_c", 20.5)))),
        Map.entry("submitStationRegistrations", (c, x) -> new OperatorApi(c).submitStationRegistrations(
            new StationRegistrationSubmitRequest().chainId("777").networkId("testnet").transactions(List.of())))));

    private static LegacyTransactionSubmitRequest transfer() {
        return new LegacyTransactionSubmitRequest().from("0x" + "1".repeat(40)).to("0x" + "2".repeat(40))
            .amount(2_100_000_000_000_000L).nonce("7").transparentOptOut(true).authPubkey(HEX)
            .authSignature(HEX + HEX);
    }

    private static List<Captured> captured() throws Exception {
        List<Captured> all = new ArrayList<>();
        JSON.readTree(FIXTURE.toFile()).get("responses").forEach(item -> all.add(new Captured(item)));
        assertFalse(all.isEmpty(), "the fixture is empty");
        return all;
    }

    @Test
    void everyCapturedOperationIsCalledHere() throws Exception {
        Set<String> operations = new TreeSet<>();
        for (Captured item : captured()) {
            operations.add(item.text("operation_id"));
        }
        assertEquals(CALLS.keySet(), operations);
    }

    @TestFactory
    Stream<DynamicTest> theClientReadsEveryCapturedAnswer() throws Exception {
        return captured().stream().map(item -> DynamicTest.dynamicTest(item.text("name"), () -> replay(item)));
    }

    private void replay(Captured item) throws Exception {
        int status = item.json.get("status").asInt();
        JsonNode body = item.json.get("body");
        node.answer(status, body.toString());
        ApiClient client = node.client(TOKEN);
        Call call = CALLS.get(item.text("operation_id"));
        if (status < 300) {
            Object answer = call.with(client, item);
            // Nothing lost, nothing renamed, no number rounded, no text turned into a number.
            assertSameJson("$", body, client.getObjectMapper().readTree(client.getObjectMapper().writeValueAsString(answer)));
        } else {
            ApiException refused = assertThrows(ApiException.class, () -> call.with(client, item));
            assertEquals(status, refused.getCode());
            assertEquals(body, JSON.readTree(refused.getResponseBody()));
        }
        assertEquals(item.text("method"), node.method);
        assertEquals(item.text("uri"), node.uri);
        boolean isPublic = item.text("role").startsWith("public");
        assertEquals(isPublic ? null : "Bearer " + TOKEN, node.authorization);
    }

    /** A null the client leaves out counts as sent; any other difference fails. */
    private static void assertSameJson(String path, JsonNode want, JsonNode got) {
        if (want.isObject()) {
            assertNotNull(got, path);
            assertTrue(got.isObject(), path);
            want.fields().forEachRemaining(field -> {
                String name = path + "." + field.getKey();
                JsonNode value = got.get(field.getKey());
                if (field.getValue().isNull()) {
                    assertTrue(value == null || value.isNull(), name);
                } else {
                    assertSameJson(name, field.getValue(), value);
                }
            });
            got.fieldNames().forEachRemaining(name -> assertTrue(want.has(name), path + "." + name + ": invented"));
        } else if (want.isArray()) {
            assertNotNull(got, path);
            assertEquals(want.size(), got.size(), path);
            for (int i = 0; i < want.size(); i++) {
                assertSameJson(path + "[" + i + "]", want.get(i), got.get(i));
            }
        } else if (want.isNumber()) {
            assertNotNull(got, path);
            assertTrue(got.isNumber(), path + " is no longer a number");
            assertEquals(0, want.decimalValue().compareTo(got.decimalValue()), path);
        } else {
            assertEquals(want, got, path);
        }
    }

    private static JsonNode answer(String name) throws Exception {
        for (Captured item : captured()) {
            if (item.text("name").equals(name)) {
                return item.json.get("body");
            }
        }
        throw new AssertionError("no captured answer named " + name);
    }

    /** The example in README.md; keep the two the same. */
    @Test
    void theReadmeExampleWorks() throws Exception {
        ApiClient client = node.client(null);
        node.answer(200, answer("network info").toString());
        long height = new PublicApi(client).networkInfo().getChainHeight();
        client.setBearerToken(TOKEN);
        node.answer(200, answer("account").toString());
        String balance = new ReaderApi(client).getAddress("0x" + "1".repeat(40)).getData().getBalance();
        assertEquals(2, height);
        assertEquals("1000000000", balance);
    }

    @Test
    void amountsBeyondADoubleStayExact() throws Exception {
        String amount = "18446744073709551615";
        ObjectNode bonds = answer("node bonds").deepCopy();
        ((ObjectNode) bonds.get("bonds").get(0)).put("principal_base_units", amount);
        node.answer(200, bonds.toString());
        NodeBondList read = new ReaderApi(node.client(TOKEN)).listNodeBonds(null, null);
        assertEquals(amount, read.getBonds().get(0).getPrincipalBaseUnits());
    }

    @Test
    void aTransferSendsItsAmountAsAWholeNumber() throws Exception {
        node.answer(202, answer("transfer").toString());
        new ContributorApi(node.client(TOKEN)).submitTransaction(transfer());
        assertTrue(node.body.contains("\"amount\":2100000000000000"), node.body);
        assertTrue(node.body.contains("\"nonce\":\"7\""), node.body);
        assertFalse(node.body.contains("null"), node.body);
    }

    @Test
    void anOperatorTokenShowsMoreHealth() throws Exception {
        node.answer(200, answer("health for the operator").toString());
        ApiClient client = node.client(null);
        Health health = new PublicApi(client).health(Map.of("Authorization", "Bearer " + TOKEN));
        assertEquals("Bearer " + TOKEN, node.authorization);
        assertNotNull(health.getUptimeSeconds());
    }

    @Test
    void readinessChecksKeepTheirOwnFields() throws Exception {
        node.answer(200, answer("readiness for the operator").toString());
        Readiness readiness = new PublicApi(node.client(null)).readiness();
        assertEquals("ok", readiness.getChecks().get("storage").get("status"));
        assertNotNull(readiness.getChecks().get("storage").get("height"));
    }

    @Test
    void aNewerNodeDoesNotBreakTheClient() throws Exception {
        ObjectNode commit = answer("commit").deepCopy();
        commit.put("propagation", "a_later_value").put("a_later_field", 1);
        node.answer(201, commit.toString());
        TransactionAccepted accepted = new ContributorApi(node.client(TOKEN)).submitContributionCommit(
            new ContributionCommitRequest().contributor("contributor").stationId("station").commitHash(HEX));
        assertEquals(TransactionAccepted.PropagationEnum.UNKNOWN_DEFAULT_OPEN_API, accepted.getPropagation());
        assertEquals(commit.get("id").asText(), accepted.getId());
    }

    /** A node from before the history rows carried a nonce. */
    @Test
    void anOlderNodesHistoryRowIsRead() throws Exception {
        ObjectNode history = answer("address transactions").deepCopy();
        ObjectNode row = (ObjectNode) history.path("data").path("transactions").get(0);
        assertNotNull(row.remove("nonce"));
        node.answer(200, history.toString());
        AddressTransaction read = new ReaderApi(node.client(TOKEN))
            .listAddressTransactions("0x" + HEX, null, null, null, null).getData().getTransactions().get(0);
        assertNull(read.getNonce());
        assertEquals(row.path("tx_id").asText(), read.getTxId());
    }

    @Test
    void aRefusalCanBeReadAsAnError() throws Exception {
        node.answer(409, answer("transfer seen before").toString());
        ApiClient client = node.client(TOKEN);
        ApiException refused =
            assertThrows(ApiException.class, () -> new ContributorApi(client).submitTransaction(transfer()));
        ErrorEnvelope error = client.getObjectMapper().readValue(refused.getResponseBody(), ErrorEnvelope.class);
        assertEquals("REPLAY_REJECTED", error.getError().getCode());
    }

    @Test
    void anUnknownCommitIsA404WithAStatusBody() throws Exception {
        node.answer(404, answer("commit not found").toString());
        ApiClient client = node.client(null);
        ApiException refused =
            assertThrows(ApiException.class, () -> new PublicApi(client).getCommitStatus("none"));
        ContributionStatus status =
            client.getObjectMapper().readValue(refused.getResponseBody(), ContributionStatus.class);
        assertEquals("not_found", status.getStatus());
        assertNull(node.authorization);
    }

    /** The generated client on its own: the token stays with the node the user named. */
    @Test
    void aRedirectNeverTakesTheTokenToAnotherServer() throws Exception {
        eachRedirect((other, call) -> {
            try {
                call.with(new ApiClient().setBasePath(node.address()).setBearerToken(TOKEN), null);
            } catch (ApiException refused) {
                assertNull(other.method);
            }
            assertEquals("Bearer " + TOKEN, node.authorization);
            assertNull(other.authorization);
        });
    }

    /** A NodeClient asks no other server and takes no answer from one. */
    @Test
    void aNodeClientFollowsNoRedirect() throws Exception {
        eachRedirect((other, call) -> {
            ApiException refused =
                assertThrows(ApiException.class, () -> call.with(node.client(TOKEN), null));
            assertEquals(3, refused.getCode() / 100);
            assertNull(other.method);
        });
    }

    private interface RedirectCheck {
        void run(StubNode other, Call call);
    }

    private void eachRedirect(RedirectCheck check) throws Exception {
        List<Call> calls = List.of(
            (c, x) -> new ReaderApi(c).getAddress("0x" + HEX),
            (c, x) -> new ContributorApi(c).submitTransaction(transfer()));
        try (StubNode other = new StubNode()) {
            for (String host : List.of("127.0.0.1", "localhost")) {
                for (int status : List.of(301, 302, 303, 307, 308)) {
                    for (Call call : calls) {
                        other.answer(200, "{}");
                        node.redirect(status, host, other);
                        check.run(other, call);
                    }
                }
            }
        }
    }
}
