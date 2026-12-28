# ReaderApi

All URIs are relative to *http://localhost:8556*

| Method | HTTP request | Description |
|------------- | ------------- | -------------|
| [**getAddress**](ReaderApi.md#getAddress) | **GET** /addresses/{address} |  |
| [**getStationRegistration**](ReaderApi.md#getStationRegistration) | **GET** /transactions/station/registrations/{station_id} |  |
| [**getTransactionStatus**](ReaderApi.md#getTransactionStatus) | **GET** /transactions/{tx_id}/status |  |
| [**listAddressTransactions**](ReaderApi.md#listAddressTransactions) | **GET** /addresses/{address}/transactions |  |
| [**listContributionStatuses**](ReaderApi.md#listContributionStatuses) | **GET** /transactions/contributions/status |  |
| [**listNetworkProducers**](ReaderApi.md#listNetworkProducers) | **GET** /network/producers |  |
| [**listNodeBonds**](ReaderApi.md#listNodeBonds) | **GET** /node/bonds |  |
| [**listStationObservations**](ReaderApi.md#listStationObservations) | **GET** /transactions/contributions/{station_id}/observations |  |
| [**oracleStatus**](ReaderApi.md#oracleStatus) | **GET** /transactions/oracle/status |  |
| [**stakeStatus**](ReaderApi.md#stakeStatus) | **GET** /transactions/stake/{address} |  |



## getAddress

> AccountEnvelope getAddress(address)



Account balance and the exact nonce the next transfer must carry.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.ReaderApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        ReaderApi apiInstance = new ReaderApi(defaultClient);
        String address = "address_example"; // String | 
        try {
            AccountEnvelope result = apiInstance.getAddress(address);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling ReaderApi#getAddress");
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
| **address** | **String**|  | |

### Return type

[**AccountEnvelope**](AccountEnvelope.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |
| **404** | The chain has no account for this address |  -  |


## getStationRegistration

> StationRegistration getStationRegistration(stationId)



Who owns a station and whether it is active. Not wrapped in the ok/data envelope. elevation_meters is null for every caller except the node operator.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.ReaderApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        ReaderApi apiInstance = new ReaderApi(defaultClient);
        String stationId = "stationId_example"; // String | 
        try {
            StationRegistration result = apiInstance.getStationRegistration(stationId);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling ReaderApi#getStationRegistration");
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
| **stationId** | **String**|  | |

### Return type

[**StationRegistration**](StationRegistration.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |
| **404** | Station not registered |  -  |


## getTransactionStatus

> TransactionStatusEnvelope getTransactionStatus(txId)



pending, included or unknown, within the blocks the node keeps in memory. unknown is not proof that a transaction failed.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.ReaderApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        ReaderApi apiInstance = new ReaderApi(defaultClient);
        String txId = "txId_example"; // String | 
        try {
            TransactionStatusEnvelope result = apiInstance.getTransactionStatus(txId);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling ReaderApi#getTransactionStatus");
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
| **txId** | **String**|  | |

### Return type

[**TransactionStatusEnvelope**](TransactionStatusEnvelope.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |


## listAddressTransactions

> AddressTransactionsEnvelope listAddressTransactions(address, limit, offset, creditLimit, creditAfter)



Transactions of one address in the blocks this node keeps, newest first. A transfer&#39;s row carries the account nonce it used. A new block shifts the offsets, so a row can appear on two pages; tx_id is unique.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.ReaderApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        ReaderApi apiInstance = new ReaderApi(defaultClient);
        String address = "address_example"; // String | 
        Integer limit = 20; // Integer | 
        Integer offset = 0; // Integer | 
        Integer creditLimit = 56; // Integer | Defaults to limit
        String creditAfter = "creditAfter_example"; // String | The credit_next_cursor of the last answer
        try {
            AddressTransactionsEnvelope result = apiInstance.listAddressTransactions(address, limit, offset, creditLimit, creditAfter);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling ReaderApi#listAddressTransactions");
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
| **address** | **String**|  | |
| **limit** | **Integer**|  | [optional] [default to 20] |
| **offset** | **Integer**|  | [optional] [default to 0] |
| **creditLimit** | **Integer**| Defaults to limit | [optional] |
| **creditAfter** | **String**| The credit_next_cursor of the last answer | [optional] |

### Return type

[**AddressTransactionsEnvelope**](AddressTransactionsEnvelope.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |
| **400** | Not an address |  -  |


## listContributionStatuses

> ContributionStatusList listContributionStatuses(limit, offset, status)



Commits the node still tracks, newest first. Not wrapped in the ok/data envelope.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.ReaderApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        ReaderApi apiInstance = new ReaderApi(defaultClient);
        Integer limit = 56; // Integer | 
        Integer offset = 56; // Integer | 
        String status = "status_example"; // String | 
        try {
            ContributionStatusList result = apiInstance.listContributionStatuses(limit, offset, status);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling ReaderApi#listContributionStatuses");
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
| **limit** | **Integer**|  | [optional] |
| **offset** | **Integer**|  | [optional] |
| **status** | **String**|  | [optional] |

### Return type

[**ContributionStatusList**](ContributionStatusList.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |


## listNetworkProducers

> NetworkProducers listNetworkProducers(window)



Authorized producer set that signs the next block (producer_id, hex public_key, payout_address from State.producer_set_history), with per-key last_produced_height and blocks_in_window over the newest in-memory blocks. Not wrapped in the ok/data envelope.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.ReaderApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        ReaderApi apiInstance = new ReaderApi(defaultClient);
        Integer window = 256; // Integer | Recent blocks to scan for activity (clamped)
        try {
            NetworkProducers result = apiInstance.listNetworkProducers(window);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling ReaderApi#listNetworkProducers");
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
| **window** | **Integer**| Recent blocks to scan for activity (clamped) | [optional] [default to 256] |

### Return type

[**NetworkProducers**](NetworkProducers.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | Producer set at the tip with bounded recent activity |  -  |
| **401** | Missing bearer token |  -  |
| **500** | Producer set history invalid |  -  |


## listNodeBonds

> NodeBondList listNodeBonds(limit, after)



Registered node bonds in deployment-id order (keyset pagination). Returns 404 while the Node feature is not scheduled on this process. Not wrapped in the ok/data envelope.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.ReaderApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        ReaderApi apiInstance = new ReaderApi(defaultClient);
        Integer limit = 50; // Integer | Page size (clamped)
        String after = "after_example"; // String | next_after from the previous page
        try {
            NodeBondList result = apiInstance.listNodeBonds(limit, after);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling ReaderApi#listNodeBonds");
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
| **limit** | **Integer**| Page size (clamped) | [optional] [default to 50] |
| **after** | **String**| next_after from the previous page | [optional] |

### Return type

[**NodeBondList**](NodeBondList.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | One page of registered bonds plus next_after cursor |  -  |
| **400** | Malformed after cursor |  -  |
| **401** | Missing bearer token |  -  |
| **404** | Node feature not scheduled; empty body |  -  |
| **503** | Node bond state unavailable |  -  |


## listStationObservations

> ObservationListEnvelope listStationObservations(stationId, after, offset, limit)



One station&#39;s published observations, oldest first. Continue with after&#x3D;next_after and offset&#x3D;next_offset while has_more.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.ReaderApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        ReaderApi apiInstance = new ReaderApi(defaultClient);
        String stationId = "stationId_example"; // String | 
        Integer after = 56; // Integer | 
        Integer offset = 56; // Integer | 
        Integer limit = 50; // Integer | 
        try {
            ObservationListEnvelope result = apiInstance.listStationObservations(stationId, after, offset, limit);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling ReaderApi#listStationObservations");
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
| **stationId** | **String**|  | |
| **after** | **Integer**|  | [optional] |
| **offset** | **Integer**|  | [optional] |
| **limit** | **Integer**|  | [optional] [default to 50] |

### Return type

[**ObservationListEnvelope**](ObservationListEnvelope.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |


## oracleStatus

> OracleStatus oracleStatus()



Not wrapped in the ok/data envelope.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.ReaderApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        ReaderApi apiInstance = new ReaderApi(defaultClient);
        try {
            OracleStatus result = apiInstance.oracleStatus();
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling ReaderApi#oracleStatus");
            System.err.println("Status code: " + e.getCode());
            System.err.println("Reason: " + e.getResponseBody());
            System.err.println("Response headers: " + e.getResponseHeaders());
            e.printStackTrace();
        }
    }
}
```

### Parameters

This endpoint does not need any parameter.

### Return type

[**OracleStatus**](OracleStatus.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | Current oracle quorum status |  -  |


## stakeStatus

> StakeStatus stakeStatus(address)



Not wrapped in the ok/data envelope.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.ReaderApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        ReaderApi apiInstance = new ReaderApi(defaultClient);
        String address = "address_example"; // String | 
        try {
            StakeStatus result = apiInstance.stakeStatus(address);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling ReaderApi#stakeStatus");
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
| **address** | **String**|  | |

### Return type

[**StakeStatus**](StakeStatus.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | State-backed stake snapshot |  -  |

