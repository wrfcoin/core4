# PublicApi

All URIs are relative to *http://localhost:8556*

| Method | HTTP request | Description |
|------------- | ------------- | -------------|
| [**forecastStatus**](PublicApi.md#forecastStatus) | **GET** /forecast/late-score |  |
| [**getBlock**](PublicApi.md#getBlock) | **GET** /chain/block/{height} |  |
| [**getCommitStatus**](PublicApi.md#getCommitStatus) | **GET** /transactions/commit/{commit_id}/status |  |
| [**getForecastBucket**](PublicApi.md#getForecastBucket) | **GET** /forecast/late-score/buckets/{id} |  |
| [**getForecastRecord**](PublicApi.md#getForecastRecord) | **GET** /forecast/late-score/records/{commit_id} |  |
| [**health**](PublicApi.md#health) | **GET** /health |  |
| [**listBlocks**](PublicApi.md#listBlocks) | **GET** /chain/blocks |  |
| [**networkInfo**](PublicApi.md#networkInfo) | **GET** /network/info |  |
| [**readiness**](PublicApi.md#readiness) | **GET** /readyz |  |



## forecastStatus

> ForecastStatusEnvelope forecastStatus()



Whether forecast scoring is in force, its oracle set, limits and counts.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.PublicApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");

        PublicApi apiInstance = new PublicApi(defaultClient);
        try {
            ForecastStatusEnvelope result = apiInstance.forecastStatus();
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling PublicApi#forecastStatus");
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

[**ForecastStatusEnvelope**](ForecastStatusEnvelope.md)

### Authorization

No authorization required

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |


## getBlock

> BlockEnvelope getBlock(height)



One block by height.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.PublicApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");

        PublicApi apiInstance = new PublicApi(defaultClient);
        Long height = 56L; // Long | 
        try {
            BlockEnvelope result = apiInstance.getBlock(height);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling PublicApi#getBlock");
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
| **height** | **Long**|  | |

### Return type

[**BlockEnvelope**](BlockEnvelope.md)

### Authorization

No authorization required

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |
| **404** | Block not found |  -  |


## getCommitStatus

> ContributionStatus getCommitStatus(commitId)



Progress of one observation or forecast commit. Not wrapped in the ok/data envelope.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.PublicApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");

        PublicApi apiInstance = new PublicApi(defaultClient);
        String commitId = "commitId_example"; // String | 
        try {
            ContributionStatus result = apiInstance.getCommitStatus(commitId);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling PublicApi#getCommitStatus");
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
| **commitId** | **String**|  | |

### Return type

[**ContributionStatus**](ContributionStatus.md)

### Authorization

No authorization required

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |
| **404** | Commit not found; the body is a ContributionStatus with status not_found |  -  |


## getForecastBucket

> ForecastBucketEnvelope getForecastBucket(id)



The forecasts competing for one station, variable, lead and hour.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.PublicApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");

        PublicApi apiInstance = new PublicApi(defaultClient);
        String id = "id_example"; // String | 
        try {
            ForecastBucketEnvelope result = apiInstance.getForecastBucket(id);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling PublicApi#getForecastBucket");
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
| **id** | **String**|  | |

### Return type

[**ForecastBucketEnvelope**](ForecastBucketEnvelope.md)

### Authorization

No authorization required

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |
| **404** | No open bucket with this id |  -  |


## getForecastRecord

> ForecastRecordEnvelope getForecastRecord(commitId)



One recorded forecast and its bucket.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.PublicApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");

        PublicApi apiInstance = new PublicApi(defaultClient);
        String commitId = "commitId_example"; // String | 
        try {
            ForecastRecordEnvelope result = apiInstance.getForecastRecord(commitId);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling PublicApi#getForecastRecord");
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
| **commitId** | **String**|  | |

### Return type

[**ForecastRecordEnvelope**](ForecastRecordEnvelope.md)

### Authorization

No authorization required

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |
| **404** | No recorded forecast with this commit id |  -  |


## health

> Health health()



Anyone gets status only. The other fields are sent to a caller on the node&#39;s own machine or with an operator token. Not wrapped in the ok/data envelope.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.PublicApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");

        PublicApi apiInstance = new PublicApi(defaultClient);
        try {
            Health result = apiInstance.health();
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling PublicApi#health");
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

[**Health**](Health.md)

### Authorization

No authorization required

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |


## listBlocks

> BlockListEnvelope listBlocks(limit)



The newest blocks, oldest first.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.PublicApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");

        PublicApi apiInstance = new PublicApi(defaultClient);
        Integer limit = 20; // Integer | Clamped to 1..100
        try {
            BlockListEnvelope result = apiInstance.listBlocks(limit);
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling PublicApi#listBlocks");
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
| **limit** | **Integer**| Clamped to 1..100 | [optional] [default to 20] |

### Return type

[**BlockListEnvelope**](BlockListEnvelope.md)

### Authorization

No authorization required

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |


## networkInfo

> NetworkInfo networkInfo()



Chain identity, height, sync state and the network fee of the next block. Not wrapped in the ok/data envelope.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.PublicApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");

        PublicApi apiInstance = new PublicApi(defaultClient);
        try {
            NetworkInfo result = apiInstance.networkInfo();
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling PublicApi#networkInfo");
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

[**NetworkInfo**](NetworkInfo.md)

### Authorization

No authorization required

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | OK |  -  |


## readiness

> Readiness readiness()



Anyone gets status only. uptime_seconds and checks are sent to a caller on the node&#39;s own machine or with an operator token. Not wrapped in the ok/data envelope.

### Example

```java
// Import classes:
import com.wrfcoin.sdk.ApiClient;
import com.wrfcoin.sdk.ApiException;
import com.wrfcoin.sdk.Configuration;
import com.wrfcoin.sdk.models.*;
import com.wrfcoin.sdk.api.PublicApi;

public class Example {
    public static void main(String[] args) {
        ApiClient defaultClient = Configuration.getDefaultApiClient();
        defaultClient.setBasePath("http://localhost:8556");

        PublicApi apiInstance = new PublicApi(defaultClient);
        try {
            Readiness result = apiInstance.readiness();
            System.out.println(result);
        } catch (ApiException e) {
            System.err.println("Exception when calling PublicApi#readiness");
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

[**Readiness**](Readiness.md)

### Authorization

No authorization required

### HTTP request headers

- **Content-Type**: Not defined
- **Accept**: application/json


### HTTP response details
| Status code | Description | Response headers |
|-------------|-------------|------------------|
| **200** | Node is ready |  -  |
| **503** | Node is not ready; the body has the same fields |  -  |

