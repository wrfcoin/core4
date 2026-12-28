# ContributorApi

All URIs are relative to *http://localhost:8556*

| Method | HTTP request | Description |
|------------- | ------------- | -------------|
| [**submitContributionCommit**](ContributorApi.md#submitContributionCommit) | **POST** /transactions/contribution/commit |  |
| [**submitContributionReveal**](ContributorApi.md#submitContributionReveal) | **POST** /transactions/contribution/reveal |  |
| [**submitTransaction**](ContributorApi.md#submitTransaction) | **POST** /transactions/submit |  |



## submitContributionCommit

> TransactionAccepted submitContributionCommit(contributionCommitRequest)



201 means admitted to this node&#39;s mempool, not yet in a block. Not wrapped in the ok/data envelope.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.ContributorApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        ContributorApi apiInstance = new ContributorApi(defaultClient);
        ContributionCommitRequest contributionCommitRequest = new ContributionCommitRequest(); // ContributionCommitRequest | 
        try {
            TransactionAccepted result = apiInstance.submitContributionCommit(contributionCommitRequest);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling ContributorApi#submitContributionCommit");
            System.err.println("Status code: " + e.getCode());
            System.err.println("Reason: " + e.getResponseBody());
            System.err.println("Response headers: " + e.getResponseHeaders());
            e.printStackTrace();
        }
    }
}
```

### Parameters


| Name | Type | Description  | Notes |
|------------- | ------------- | ------------- | -------------|
| **contributionCommitRequest** | [**ContributionCommitRequest**](ContributionCommitRequest.md)|  | |

### Return type

[**TransactionAccepted**](TransactionAccepted.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: application/json
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **201** | Commit admitted |  -  |
| **400** | Refused by the mempool |  -  |
| **401** | Missing bearer token |  -  |
| **403** | Token unknown or below Contributor, or too many stations for this identity |  -  |
| **422** | A field is malformed |  -  |
| **429** | Rate limited; see the Retry-After header |  -  |
| **503** | Station limit table full; see the Retry-After header |  -  |


## submitContributionReveal

> TransactionAccepted submitContributionReveal(contributionRevealRequest)



201 means admitted to this node&#39;s mempool, not yet in a block. Not wrapped in the ok/data envelope.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.ContributorApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        ContributorApi apiInstance = new ContributorApi(defaultClient);
        ContributionRevealRequest contributionRevealRequest = new ContributionRevealRequest(); // ContributionRevealRequest | 
        try {
            TransactionAccepted result = apiInstance.submitContributionReveal(contributionRevealRequest);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling ContributorApi#submitContributionReveal");
            System.err.println("Status code: " + e.getCode());
            System.err.println("Reason: " + e.getResponseBody());
            System.err.println("Response headers: " + e.getResponseHeaders());
            e.printStackTrace();
        }
    }
}
```

### Parameters


| Name | Type | Description  | Notes |
|------------- | ------------- | ------------- | -------------|
| **contributionRevealRequest** | [**ContributionRevealRequest**](ContributionRevealRequest.md)|  | |

### Return type

[**TransactionAccepted**](TransactionAccepted.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: application/json
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **201** | Reveal admitted |  -  |
| **400** | Refused by the mempool |  -  |
| **401** | Missing bearer token |  -  |
| **403** | Token unknown or below Contributor |  -  |
| **422** | A field is malformed or the payload does not match commit_hash |  -  |


## submitTransaction

> TransferAcceptedEnvelope submitTransaction(legacyTransactionSubmitRequest)



Submit a transfer the sender signed locally. auth_signature is ed25519 over \&quot;wrfcoin_transparent_transfer_auth_v2\&quot; || str(chain_id) || str(network_id) || str(from) || str(to) || u64le(amount) || u64le(nonce), where str is u32le(byte length) || UTF-8. nonce must equal the account&#39;s current nonce. transparent_opt_out must be true. Vector: contract-fixtures/transparent-transfer-auth-vector-777.json.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.ContributorApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        ContributorApi apiInstance = new ContributorApi(defaultClient);
        LegacyTransactionSubmitRequest legacyTransactionSubmitRequest = new LegacyTransactionSubmitRequest(); // LegacyTransactionSubmitRequest | 
        try {
            TransferAcceptedEnvelope result = apiInstance.submitTransaction(legacyTransactionSubmitRequest);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling ContributorApi#submitTransaction");
            System.err.println("Status code: " + e.getCode());
            System.err.println("Reason: " + e.getResponseBody());
            System.err.println("Response headers: " + e.getResponseHeaders());
            e.printStackTrace();
        }
    }
}
```

### Parameters


| Name | Type | Description  | Notes |
|------------- | ------------- | ------------- | -------------|
| **legacyTransactionSubmitRequest** | [**LegacyTransactionSubmitRequest**](LegacyTransactionSubmitRequest.md)|  | |

### Return type

[**TransferAcceptedEnvelope**](TransferAcceptedEnvelope.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: application/json
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **202** | In this node&#39;s mempool. Not yet in a block. |  -  |
| **400** | Refused; error.code says why |  -  |
| **401** | No bearer token |  -  |
| **403** | Token unknown or below Contributor |  -  |
| **409** | No refusal of the payment. REPLAY_REJECTED: this node saw the same sender and nonce in the last 10 minutes; it does not say whether that transfer reached a block. TRANSACTION_ALREADY_PENDING: a transfer with this sender and nonce still waits in this node&#39;s mempool. In both cases it may be this transfer or another one. |  -  |
| **422** | Missing or malformed nonce |  -  |
| **429** | Rate limited |  -  |

