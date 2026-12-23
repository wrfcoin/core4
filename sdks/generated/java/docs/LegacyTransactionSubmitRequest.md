

# LegacyTransactionSubmitRequest


## Properties

| Name | Type | Description | Notes |
|------------ | ------------- | ------------- | -------------|
|**from** | **String** | The exact string that was signed |  |
|**to** | **String** | The exact string that was signed |  |
|**amount** | **Long** | Base units |  |
|**nonce** | **String** |  |  |
|**transparentOptOut** | **Boolean** | Must be true |  |
|**transparentOptOutReason** | **String** |  |  [optional] |
|**authPubkey** | **String** |  |  [optional] |
|**authSignature** | **String** |  |  [optional] |
|**fee** | **Long** | The network fee the sender was shown. Refused with FEE_BELOW_MINIMUM if the chain now charges more. |  [optional] |
|**passkeyAuth** | **Object** | Alternative to the ed25519 fields |  [optional] |
|**sessionKeyAuth** | **Object** | Alternative to the ed25519 fields |  [optional] |
|**taggedKeyAuth** | **Object** | Post-quantum alternative to the ed25519 fields |  [optional] |
|**securityKeyAuth** | **Object** | Also required when the account has a security-key policy |  [optional] |
|**sponsorship** | **Object** | A sponsor&#39;s signed promise to pay the fee |  [optional] |



