# Java client for the WRFCoin node API

A client for the API that a WRFCoin node serves, for Java 11 or newer. It covers the operations in
[`docs/api/launch-api.openapi.yaml`](../../docs/api/launch-api.openapi.yaml): node status, blocks,
accounts, transfers, stations, observations, forecasts, producers and node bonds. The node has more
routes than that; they are listed in
[`docs/api/launch-api.uncovered.txt`](../../docs/api/launch-api.uncovered.txt).

It is not published to Maven Central yet. Build it from source.

## Build

You need a JDK (11 or newer) and Maven.

```shell
git clone https://github.com/wrfcoin/core4.git
cd core4
mvn -f sdks/java/pom.xml install
```

This runs the tests and puts the client into your local Maven repository. Then add it to your
project:

```xml
<dependency>
    <groupId>com.wrfcoin</groupId>
    <artifactId>wrfcoin-node-client</artifactId>
    <version>0.1.0</version>
</dependency>
```

## Use

```java
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.api.PublicApi;
import com.wrfcoin.sdk.api.ReaderApi;

ApiClient client = new ApiClient().setBasePath("http://localhost:8556");

// No token needed.
long height = new PublicApi(client).networkInfo().getChainHeight();

// Needs a reader token from the operator of the node.
client.setBearerToken(token);
String balance = new ReaderApi(client).getAddress(address).getData().getBalance();
```

| Class            | Token       |
| ---------------- | ----------- |
| `PublicApi`      | none        |
| `ReaderApi`      | reader      |
| `ContributorApi` | contributor |
| `OperatorApi`    | operator    |

- **Amounts** in answers are text, in base units: `"100000000"` is 1 WRF. Use
  `java.math.BigInteger`, not `double`.
- **Transfers** must be signed before you send them. This client does not sign. The description of
  `POST /transactions/submit` says which bytes to sign, and
  `contract-fixtures/transparent-transfer-auth-vector-777.json` holds a worked example.
- **Refusals** throw `ApiException`. `getCode()` is the HTTP status and `getResponseBody()` is the
  node's answer; its `error.code` says why.
- **Values this version does not know** are read as `UNKNOWN_DEFAULT_OPEN_API`, so a newer node does
  not break it.

## Change it

- `sdks/generated/java` is written by the generator. Do not edit it. Change the API description or
  `generator.yaml`, then run `./sdks/java/regenerate.sh` (it needs Docker). CI fails if the two
  differ.
- Everything in `sdks/java` is written by hand: the build file, the settings and the tests.
- The tests replay answers captured from the real node code, so a client that loses a field or
  rounds a number fails.
