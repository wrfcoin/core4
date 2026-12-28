

# NodeBond


## Properties

| Name | Type | Description | Notes |
|------------ | ------------- | ------------- | -------------|
|**deploymentId** | **String** |  |  |
|**status** | [**StatusEnum**](#StatusEnum) |  |  |
|**principalBaseUnits** | **String** |  |  |
|**escrowBalanceBaseUnits** | **String** | Null when the chain has no such account |  |
|**jailed** | **Boolean** | Null while the chain does not track node fraud |  |
|**registeredEpoch** | **String** |  |  |
|**lastChangeEpoch** | **String** |  |  |
|**exitEffectiveHeight** | **String** | Null unless the bond is exiting |  |
|**payoutAccount** | **String** |  |  |
|**ownerAccount** | **String** |  |  |
|**serviceAlias** | **String** |  |  |
|**updatePending** | **Boolean** |  |  |



## Enum: StatusEnum

| Name | Value |
|---- | -----|
| REGISTERED | &quot;REGISTERED&quot; |
| EXITING | &quot;EXITING&quot; |
| UNKNOWN_DEFAULT_OPEN_API | &quot;unknown_default_open_api&quot; |



