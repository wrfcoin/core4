

# AddressTransaction


## Properties

| Name | Type | Description | Notes |
|------------ | ------------- | ------------- | -------------|
|**eventId** | **String** |  |  |
|**txId** | **String** |  |  |
|**txType** | **String** |  |  |
|**sender** | **String** | Not the payer of a transfer; that is the from field. |  |
|**blockHeight** | **Long** |  |  |
|**direction** | [**DirectionEnum**](#DirectionEnum) |  |  |
|**from** | **String** | Null unless this is a transfer, like to, counterparty, amount_base_units, nonce and kind. |  |
|**to** | **String** |  |  |
|**counterparty** | **String** |  |  |
|**amountBaseUnits** | **String** |  |  |
|**nonce** | **String** | The number of the paying account that this transfer used. |  |
|**kind** | [**KindEnum**](#KindEnum) |  |  |
|**settlement** | [**SettlementEnum**](#SettlementEnum) |  |  |



## Enum: DirectionEnum

| Name | Value |
|---- | -----|
| SENT | &quot;sent&quot; |
| RECEIVED | &quot;received&quot; |
| SELF | &quot;self&quot; |
| UNKNOWN | &quot;unknown&quot; |
| UNKNOWN_DEFAULT_OPEN_API | &quot;unknown_default_open_api&quot; |



## Enum: KindEnum

| Name | Value |
|---- | -----|
| TRANSFER | &quot;transfer&quot; |
| UNKNOWN_DEFAULT_OPEN_API | &quot;unknown_default_open_api&quot; |



## Enum: SettlementEnum

| Name | Value |
|---- | -----|
| INCLUDED | &quot;included&quot; |
| UNKNOWN_DEFAULT_OPEN_API | &quot;unknown_default_open_api&quot; |



