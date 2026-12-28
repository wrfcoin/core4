

# StakeStatus


## Properties

| Name | Type | Description | Notes |
|------------ | ------------- | ------------- | -------------|
|**address** | **String** |  |  |
|**stakeRequired** | **String** |  |  |
|**stakeLocked** | **String** |  |  |
|**spendableBalance** | **String** |  |  |
|**earnedBalanceTotal** | **String** |  |  |
|**contributionRewards** | [**ContributionRewards**](ContributionRewards.md) |  |  |
|**maturityPercent** | **Double** | The percentage is capped at 100.0. A zero stake requirement also returns 100.0, including when the account is absent. Check maturity_measured before interpreting this as a measured percentage. |  |
|**accountInitialized** | **Boolean** | Optional for backward compatibility with older nodes (no default assumed when omitted). False when the account is absent from state and the handler returns zero for the account balance fields. |  [optional] |
|**maturityMeasured** | **Boolean** | Optional for backward compatibility with older nodes. True only when account_initialized is true and stake_required is greater than zero. |  [optional] |
|**note** | **String** |  |  |



