

# TransactionAccepted


## Properties

| Name | Type | Description | Notes |
|------------ | ------------- | ------------- | -------------|
|**id** | **String** |  |  |
|**txType** | **String** |  |  |
|**localAcceptance** | [**LocalAcceptanceEnum**](#LocalAcceptanceEnum) |  |  |
|**propagation** | [**PropagationEnum**](#PropagationEnum) | Whether the node passed it on to its peers |  |
|**propagationError** | [**PropagationErrorEnum**](#PropagationErrorEnum) | Only sent when propagation failed |  [optional] |



## Enum: LocalAcceptanceEnum

| Name | Value |
|---- | -----|
| ACCEPTED | &quot;accepted&quot; |
| UNKNOWN_DEFAULT_OPEN_API | &quot;unknown_default_open_api&quot; |



## Enum: PropagationEnum

| Name | Value |
|---- | -----|
| QUEUED | &quot;queued&quot; |
| FAILED | &quot;failed&quot; |
| DISABLED | &quot;disabled&quot; |
| UNKNOWN_DEFAULT_OPEN_API | &quot;unknown_default_open_api&quot; |



## Enum: PropagationErrorEnum

| Name | Value |
|---- | -----|
| SERIALIZE | &quot;serialize&quot; |
| FULL | &quot;full&quot; |
| CLOSED | &quot;closed&quot; |
| UNKNOWN_DEFAULT_OPEN_API | &quot;unknown_default_open_api&quot; |



