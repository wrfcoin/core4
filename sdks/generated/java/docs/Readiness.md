

# Readiness


## Properties

| Name | Type | Description | Notes |
|------------ | ------------- | ------------- | -------------|
|**status** | [**StatusEnum**](#StatusEnum) |  |  |
|**uptimeSeconds** | **Long** | Operator or local caller only |  [optional] |
|**checks** | **Map&lt;String, Map&lt;String, Object&gt;&gt;** | Operator or local caller only. One object per check, by name. Each has a status text and fields of its own. Which checks are present depends on the build and its settings. |  [optional] |



## Enum: StatusEnum

| Name | Value |
|---- | -----|
| READY | &quot;ready&quot; |
| NOT_READY | &quot;not_ready&quot; |
| UNKNOWN_DEFAULT_OPEN_API | &quot;unknown_default_open_api&quot; |



