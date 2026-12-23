# OperatorApi

All URIs are relative to *http://localhost:8556*

| Method | HTTP request | Description |
|------------- | ------------- | -------------|
| [**submitStationRegistrations**](OperatorApi.md#submitStationRegistrations) | **POST** /transactions/station/registrations |  |
| [**version**](OperatorApi.md#version) | **GET** /version |  |



## submitStationRegistrations

> StationRegistrationsAccepted submitStationRegistrations(stationRegistrationSubmitRequest)



All or nothing: one refused transaction refuses the whole batch. 201 means admitted to this node&#39;s mempool, not yet in a block. Not wrapped in the ok/data envelope.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.OperatorApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        OperatorApi apiInstance = new OperatorApi(defaultClient);
        StationRegistrationSubmitRequest stationRegistrationSubmitRequest = new StationRegistrationSubmitRequest(); // StationRegistrationSubmitRequest | 
        try {
            StationRegistrationsAccepted result = apiInstance.submitStationRegistrations(stationRegistrationSubmitRequest);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling OperatorApi#submitStationRegistrations");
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
| **stationRegistrationSubmitRequest** | [**StationRegistrationSubmitRequest**](StationRegistrationSubmitRequest.md)|  | |

### Return type

[**StationRegistrationsAccepted**](StationRegistrationsAccepted.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: application/json
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **201** | Registrations admitted to the mempool |  -  |
| **400** | Refused by the mempool |  -  |
| **401** | Missing bearer token |  -  |
| **403** | Token unknown or below Operator |  -  |
| **422** | Refused; error.message says why |  -  |


## version

> NodeVersion version()



Not wrapped in the ok/data envelope.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.auth.*;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.OperatorApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");
        
        // Configure HTTP bearer authorization: bearerAuth
        HttpBearerAuth bearerAuth = (HttpBearerAuth) defaultClient.getAuthentication("bearerAuth");
        bearerAuth.setBearerToken("BEARER TOKEN");

        OperatorApi apiInstance = new OperatorApi(defaultClient);
        try {
            NodeVersion result = apiInstance.version();
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling OperatorApi#version");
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

[**NodeVersion**](NodeVersion.md)

### Authorization

[bearerAuth](../README.md#bearerAuth)

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |

