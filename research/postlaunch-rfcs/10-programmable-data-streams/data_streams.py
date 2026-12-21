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
    latest_obs_utc: int = 0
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
        if price_per_pull <= 0:
            raise ValueError("price_per_pull must be positive")
        self.feeds[stream_id] = StreamFeed(stream_id, price_per_pull, max_staleness_secs)

    def deposit(self, consumer: str, amount: int) -> None:
        if amount <= 0:
            raise ValueError("deposit must be positive")
        self.credits[consumer] = self.credits.get(consumer, 0) + amount

    def publish_attested(self, stream_id: str, value: int, obs_utc: int, now_utc: int) -> List[str]:
        feed = self.feeds[stream_id]
        if obs_utc > now_utc or (now_utc - obs_utc) > feed.max_staleness_secs:
            raise ValueError("stale or future observation rejected")
        if obs_utc < feed.latest_obs_utc:
            raise ValueError("out-of-order observation rejected")
        feed.latest_value = value
        feed.latest_obs_utc = obs_utc
        fired: List[str] = []
        for trig in self.triggers.values():
            if not trig.settled and trig.stream_id == stream_id and value >= trig.threshold:
                trig.settled = True
                self.payouts[trig.beneficiary] = self.payouts.get(trig.beneficiary, 0) + trig.escrow_amount
                evt = f"TRIGGER_PAID:{trig.trigger_id}:{trig.beneficiary}:{trig.escrow_amount}"
                self.events.append(evt)
                fired.append(evt)
        return fired

    def register_trigger(self, trigger: ParametricTrigger, sponsor: str) -> None:
        if trigger.stream_id not in self.feeds:
            raise KeyError("unknown stream_id")
        if trigger.trigger_id in self.triggers:
            raise ValueError(f"duplicate trigger_id {trigger.trigger_id!r}")
        if not sponsor:
            raise ValueError("authenticated sponsor required to fund escrow")
        if trigger.escrow_amount <= 0:
            raise ValueError("escrow must be positive")
        bal = self.credits.get(sponsor, 0)
        if bal < trigger.escrow_amount:
            raise ValueError("insufficient credits to fund parametric trigger escrow")
        self.credits[sponsor] = bal - trigger.escrow_amount
        self.triggers[trigger.trigger_id] = dataclasses.replace(trigger, settled=False)

    def pull(self, consumer: str, stream_id: str, now_utc: int) -> PullReceipt:
        feed = self.feeds[stream_id]
        if (
            feed.latest_obs_utc == 0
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
