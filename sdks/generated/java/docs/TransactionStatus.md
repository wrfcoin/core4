

# TransactionStatus


## Properties

| Name | Type | Description | Notes |
|------------ | ------------- | ------------- | -------------|
|**txId** | **String** |  |  |
|**status** | [**StatusEnum**](#StatusEnum) |  |  |
|**windowLimited** | **Boolean** |  |  |
|**txType** | **String** |  |  [optional] |
|**blockHeight** | **Long** |  |  [optional] |
|**blockEvidence** | **Map&lt;String, Object&gt;** |  |  [optional] |



## Enum: StatusEnum

| Name | Value |
|---- | -----|
| PENDING | &quot;pending&quot; |
| INCLUDED | &quot;included&quot; |
| UNKNOWN | &quot;unknown&quot; |
| UNKNOWN_DEFAULT_OPEN_API | &quot;unknown_default_open_api&quot; |



