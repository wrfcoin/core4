//! Read-only bridge from two consecutive native replay views. The ordinary
//! settlement review remains the sole authority over its own offline ledger.
use super::{Close, Event, Grade, Id, Receipt, Review, Sha256};
use anyhow::{Context, Result, ensure};
use sha3::{Digest, Sha3_256};
use wrfcoin_shared_protocol::{
    blockchain::{
        block::{Block, STATE_ROOT_METADATA_KEY},
        chain::Blockchain,
        state::State,
    },
    common::types::Address,
    consensus::{
        mainnet_supply::Supply,
        node_settlement::EpochStatus,
        proof_of_publishing::{EmissionRole, partition_for_parent},
    },
    crypto::chain_binding::{ChainIdentity, SigningProtocolVersion},
};

/// Independently authenticated reference inputs for the post-observation
/// projection. Budget counters, prior spending and time cannot be supplied here.
#[derive(Clone, Debug)]
pub struct NativeGrades {
    pub scope: Id,
    pub batch: Id,
    pub control_evidence: Id,
    pub grades: Vec<Grade>,
    pub expected_parent: Id,
    pub expected_child: Id,
}

fn check_block(block: &Block, expected: Id) -> Result<()> {
    let identity = ChainIdentity::new("111", "mainnet");
    let computed = block.calculate_hash_for(SigningProtocolVersion::V2, Some(&identity));
    ensure!(
        expected != [0; 32] && block.hash == Some(computed) && computed.as_bytes() == &expected,
        "unexpected native block"
    );
    Ok(())
}

fn checked_view(chain: &Blockchain, expected: Id, genesis: Id) -> Result<(&Block, Supply)> {
    let block = chain.last_block().context("missing native tip")?;
    ensure!(
        chain.height > 0 && block.height == chain.height && chain.tip.as_bytes() == &expected,
        "native tip mismatch"
    );
    check_block(block, expected)?;
    let state = &chain.state;
    ensure!(
        state.emission_ledger.height() == chain.height && state.supply_violation.is_none(),
        "stale ledger or supply violation"
    );
    let supply = state
        .mainnet_supply()
        .context("native 111 headroom policy required")?;
    let ledger = state
        .supply_ledger()
        .map_err(|_| anyhow::anyhow!("invalid account ledger"))?;
    ensure!(
        ledger.held().ok() == Some(supply.in_existence),
        "issued supply mismatch"
    );
    state
        .validate_node_finalized(chain.height)
        .map_err(|_| anyhow::anyhow!("unfinalized node reserves"))?;
    let calculated: Id = Sha3_256::digest(state.state_root_material()).into();
    ensure!(
        calculated == state.state_root.0
            && block.metadata.get(STATE_ROOT_METADATA_KEY) == Some(&state.state_root.to_string()),
        "native state commitment mismatch"
    );

    // A retained block one and a post-activation registry must both agree
    // when present. Never consult process-global identity or an environment pin.
    let first = chain.block_at_height(1);
    let registry = state.node_bond_registry.as_ref();
    ensure!(
        first.is_some() || registry.is_some(),
        "missing native genesis evidence"
    );
    if let Some(b) = first {
        ensure!(
            b.height == 1
                && b.prev_block_hash == Default::default()
                && b.metadata.get("chain_id").map(String::as_str) == Some("111")
                && b.metadata.get("network_id").map(String::as_str) == Some("mainnet"),
            "invalid native genesis identity"
        );
        check_block(b, genesis)?;
    }
    if let Some(r) = registry {
        ensure!(
            r.genesis_hash == genesis && r.block_height == chain.height,
            "native registry mismatch"
        );
    }
    Ok((block, supply))
}

// Per-block ledger counters are not themselves part of the state root.
// Cross-check the contribution debit against terminal paid records, including
// earlier pending decisions that first became payable in this block.
fn contributions(parent: &State, after: &State) -> Result<u128> {
    let mut spent = 0u128;
    for id in after
        .finalized_contribution_rewards
        .difference(&parent.finalized_contribution_rewards)
    {
        let record = after
            .contribution_reward_records
            .get(id)
            .context("missing finalized decision")?;
        ensure!(
            record.reason.strip_prefix("contribution:") == Some(id.as_str())
                && (record.amount.0 == 0 || record.provenance_class.is_reward_eligible()),
            "unexpected contribution"
        );
        spent = spent
            .checked_add(record.amount.0)
            .context("contribution overflow")?;
    }
    ensure!(
        spent == after.emission_ledger.spent(EmissionRole::Contribution),
        "contribution debit mismatch"
    );
    Ok(spent)
}

fn check_mints(state: &State, height: u64, minted: u128, observations: u128) -> Result<()> {
    let mut accounted = observations;
    let producer = state
        .last_producer_settlement
        .as_ref()
        .filter(|r| r.height == height)
        .map_or(0, |r| r.amount);
    let mut attesters = 0u128;
    for row in state
        .attester_settlements
        .values()
        .filter(|r| r.finalization_height == height)
    {
        for a in &row.allocations {
            super::add(&mut attesters, a.amount)?;
        }
    }
    for (role, amount) in [
        (EmissionRole::Producer, producer),
        (EmissionRole::Attester, attesters),
    ] {
        ensure!(
            amount == state.emission_ledger.spent(role),
            "settlement debit mismatch"
        );
        super::add(&mut accounted, amount)?;
    }
    if let Some(nodes) = &state.node_settlement {
        for epoch in nodes
            .epochs
            .values()
            .filter(|e| e.maturity_height == height && e.status == EpochStatus::Paid)
        {
            for &n in epoch.payouts.values() {
                super::add(&mut accounted, n)?;
            }
        }
    }
    ensure!(accounted == minted, "unexplained native issuance");
    Ok(())
}

impl Review {
    pub(super) fn native_event(
        &self,
        parent: &Blockchain,
        observed: &Blockchain,
        input: NativeGrades,
    ) -> Result<Event> {
        ensure!(
            input.scope == self.scope && input.control_evidence != [0; 32],
            "missing control or scope mismatch"
        );
        let (prior, opening) = checked_view(parent, input.expected_parent, self.policy.genesis)?;
        let (child, closing) = checked_view(observed, input.expected_child, self.policy.genesis)?;
        ensure!(
            parent.height.checked_add(1) == Some(observed.height)
                && child.prev_block_hash == parent.tip
                && child.timestamp >= prior.timestamp,
            "nonconsecutive native views"
        );
        let state = &observed.state;
        let partition = partition_for_parent(
            child.height,
            parent.state.genesis_emission_config.as_ref(),
            || (opening.never_issued, opening.reissuable),
        );
        ensure!(
            state.emission_ledger.partition() == &partition,
            "wrong opening partition"
        );
        for role in [
            EmissionRole::Contribution,
            EmissionRole::Attester,
            EmissionRole::Producer,
            EmissionRole::Node,
            EmissionRole::Faucet,
        ] {
            ensure!(
                state.emission_ledger.spent(role) <= partition.slice(role),
                "native role overdrawn"
            );
        }
        let spent = contributions(&parent.state, state)?;
        let minted = closing
            .minted
            .checked_sub(opening.minted)
            .context("mint counter decreased")?;
        ensure!(closing.burned >= opening.burned, "burn counter decreased");
        check_mints(state, child.height, minted, spent)?;
        for grade in &input.grades {
            ensure!(
                !state.is_node_protected_account(&Address(grade.payee)),
                "protected beneficiary"
            );
        }

        // Bind the exact child in the review evidence field. Identical grades
        // and monetary deltas on a different branch cannot give the same anchor.
        let mut binding = Sha256::new();
        binding.update(b"native-forecast-review-v1/111/mainnet/");
        binding.update(input.expected_child);
        binding.update(input.control_evidence);
        Ok(Event::Close(Close {
            scope: input.scope,
            batch: input.batch,
            at: u64::try_from(child.timestamp.timestamp())?,
            height: child.height,
            parent: input.expected_parent,
            control_evidence: binding.finalize().into(),
            fresh: opening.never_issued,
            recycled: opening.reissuable,
            contribution_spent: spent,
            grades: input.grades,
        }))
    }

    /// Advance only the review ledger using independently replayed adjacent
    /// native views. A projection is never an instruction to mint.
    pub fn apply_native(
        &mut self,
        parent: &Blockchain,
        observed: &Blockchain,
        input: NativeGrades,
    ) -> Result<Receipt> {
        let event = self.native_event(parent, observed, input)?;
        self.apply(event)
    }
}
