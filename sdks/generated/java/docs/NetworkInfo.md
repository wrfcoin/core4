

# NetworkInfo


## Properties

| Name | Type | Description | Notes |
|------------ | ------------- | ------------- | -------------|
|**networkId** | **String** |  |  |
|**chainId** | **String** |  |  |
|**genesisHash** | **String** | 0x-prefixed hex, or unknown while the node has not resolved it |  |
|**chainHeight** | **Long** |  |  |
|**syncStatus** | **String** |  |  |
|**peerCount** | **Long** |  |  |
|**localPeerId** | **String** |  |  |
|**nodeVersion** | **String** |  |  |
|**nodeBuild** | **String** |  |  |
|**compiledFeatures** | **List&lt;String&gt;** | Sorted list of release-relevant Cargo features compiled into this binary. Older nodes do not send it. |  [optional] |
|**disclaimerUrl** | **String** |  |  |
|**transferFee** | [**TransferFee**](TransferFee.md) |  |  |
|**weatherWork** | **Map&lt;String, Object&gt;** |  |  [optional] |
|**supplyBaseUnits** | **Map&lt;String, Object&gt;** |  |  [optional] |



