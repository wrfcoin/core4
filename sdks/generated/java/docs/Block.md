

# Block


## Properties

| Name | Type | Description | Notes |
|------------ | ------------- | ------------- | -------------|
|**height** | **Long** |  |  |
|**timestamp** | **String** |  |  |
|**hash** | **String** |  |  |
|**prevBlockHash** | **String** |  |  |
|**txCount** | **Long** |  |  |
|**difficulty** | **Long** |  |  |
|**version** | **Long** |  |  |
|**nonce** | **Long** |  |  |
|**metadata** | **Map&lt;String, Object&gt;** |  |  |
|**producerPubkey** | **List&lt;Integer&gt;** | 32 bytes; all zero for an unsigned block |  |
|**producerSig** | **List&lt;Integer&gt;** | 64 bytes, or empty for an unsigned block |  |
|**transactions** | [**List&lt;BlockTransaction&gt;**](BlockTransaction.md) |  |  |



