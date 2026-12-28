"""Pyth/Chainlink-style pull-based metered weather data streams & parametric trigger prototype."""

from __future__ import annotations

import dataclasses
from typing import Dict, List, Optional


@dataclasses.dataclass
class StreamFeed:
    stream_id: str
    price_per_pull: int
    max_staleness_secs: int
    latest_value: int = 0
    latest_obs_utc: Optional[int] = None
    pulls_served: int = 0


@dataclasses.dataclass
class ParametricTrigger:
    trigger_id: str
    stream_id: str
    threshold: int
    beneficiary: str
    escrow_amount: int
    settled: bool = False


@dataclasses.dataclass(frozen=True)
class PullReceipt:
    stream_id: str
    consumer: str
    value: int
    obs_utc: int
    price_paid: int
    contributor_share: int
    attester_share: int
    producer_share: int
    burned_share: int


class DataStreamHub:
    def __init__(self) -> None:
        self.feeds: Dict[str, StreamFeed] = {}
        self.credits: Dict[str, int] = {}
        self.triggers: Dict[str, ParametricTrigger] = {}
        self.burned_total: int = 0
        self.payouts: Dict[str, int] = {}
        self.events: List[str] = []

    def register_feed(self, stream_id: str, price_per_pull: int, max_staleness_secs: int = 900) -> None:
        if type(price_per_pull) is not int or price_per_pull <= 0:
            raise ValueError("price_per_pull must be positive")
        if stream_id in self.feeds:
            has_pending_escrow = any(
                not t.settled and t.stream_id == stream_id for t in self.triggers.values()
            )
            if has_pending_escrow:
                raise ValueError(
                    f"cannot replace feed {stream_id!r} while unsettled escrow obligations exist"
                )
        self.feeds[stream_id] = StreamFeed(stream_id, price_per_pull, max_staleness_secs)

    def deposit(self, consumer: str, amount: int) -> None:
        if amount <= 0:
            raise ValueError("deposit must be positive")
        self.credits[consumer] = self.credits.get(consumer, 0) + amount

    def publish_attested(self, stream_id: str, value: int, obs_utc: int, now_utc: int) -> List[str]:
        if type(obs_utc) is not int or type(now_utc) is not int or obs_utc < 0:
            raise ValueError("obs_utc and now_utc must be non-negative integers")
        feed = self.feeds[stream_id]
        if obs_utc > now_utc or (now_utc - obs_utc) > feed.max_staleness_secs:
            raise ValueError("stale or future observation rejected")
        if feed.latest_obs_utc is not None and obs_utc == feed.latest_obs_utc:
            if value != feed.latest_value:
                raise ValueError(
                    f"conflicting observation at obs_utc={obs_utc}: "
                    f"existing={feed.latest_value} != got={value}"
                )
            return []
        if feed.latest_obs_utc is not None and obs_utc < feed.latest_obs_utc:
            raise ValueError("out-of-order observation rejected")

        # Stage all matching trigger settlements before mutating feed, triggers, payouts, or events.
        staged_triggers: List[ParametricTrigger] = []
        staged_payouts = dict(self.payouts)
        staged_events: List[str] = []
        for trig in self.triggers.values():
            if not trig.settled and trig.stream_id == stream_id and value >= trig.threshold:
                if type(trig.escrow_amount) is not int or trig.escrow_amount <= 0:
                    raise ValueError(f"invalid escrow_amount for trigger {trig.trigger_id!r}")
                staged_payouts[trig.beneficiary] = staged_payouts.get(trig.beneficiary, 0) + trig.escrow_amount
                staged_triggers.append(trig)
                staged_events.append(f"TRIGGER_PAID:{trig.trigger_id}:{trig.beneficiary}:{trig.escrow_amount}")

        # Commit atomically once staging succeeds.
        feed.latest_value = value
        feed.latest_obs_utc = obs_utc
        for trig in staged_triggers:
            trig.settled = True
        self.payouts = staged_payouts
        self.events.extend(staged_events)
        return staged_events

    def register_trigger(self, trigger: ParametricTrigger, sponsor: str) -> None:
        if trigger.stream_id not in self.feeds:
            raise KeyError("unknown stream_id")
        if trigger.trigger_id in self.triggers:
            raise ValueError(f"duplicate trigger_id {trigger.trigger_id!r}")
        if not sponsor:
            raise ValueError("authenticated sponsor required to fund escrow")
        if type(trigger.escrow_amount) is not int or trigger.escrow_amount <= 0:
            raise ValueError("escrow must be a positive integer")
        bal = self.credits.get(sponsor, 0)
        if bal < trigger.escrow_amount:
            raise ValueError("insufficient credits to fund parametric trigger escrow")
        self.credits[sponsor] = bal - trigger.escrow_amount
        self.triggers[trigger.trigger_id] = dataclasses.replace(trigger, settled=False)

    def pull(self, consumer: str, stream_id: str, now_utc: int) -> PullReceipt:
        feed = self.feeds[stream_id]
        if (
            feed.latest_obs_utc is None
            or feed.latest_obs_utc > now_utc
            or (now_utc - feed.latest_obs_utc) > feed.max_staleness_secs
        ):
            raise ValueError("stale or future stream observation — refusing paid pull")
        bal = self.credits.get(consumer, 0)
        if bal < feed.price_per_pull:
            raise ValueError("insufficient prepaid stream credits")
        self.credits[consumer] = bal - feed.price_per_pull
        feed.pulls_served += 1

        p = feed.price_per_pull
        contrib = (p * 70) // 100
        attest = (p * 15) // 100
        prod = (p * 10) // 100
        burned = p - contrib - attest - prod  # exact conservation (~5% burn)
        self.burned_total += burned
        self.payouts["contributors"] = self.payouts.get("contributors", 0) + contrib
        self.payouts["attesters"] = self.payouts.get("attesters", 0) + attest
        self.payouts["producers"] = self.payouts.get("producers", 0) + prod

        return PullReceipt(
            stream_id=stream_id,
            consumer=consumer,
            value=feed.latest_value,
            obs_utc=feed.latest_obs_utc,
            price_paid=p,
            contributor_share=contrib,
            attester_share=attest,
            producer_share=prod,
            burned_share=burned,
        )
