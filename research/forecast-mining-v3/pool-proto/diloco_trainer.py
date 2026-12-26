#!/usr/bin/env python3
"""3. Low-Communication Federated Training (DiLoCo-style) prototype (stdlib only).

Multiple home workstations each run H local SGD steps on their own local
weather-station dataset (bias-correction model predicting residual error from
[bias, lead_h_norm, diurnal_sin, diurnal_cos]), then send ONE int16-quantized
pseudo-gradient delta instead of syncing after every gradient step.

Demonstrates:
  - ~H x bandwidth reduction vs naive per-step synchronization
  - Out-of-sample MSE improvement across outer rounds
  - Exact integer-quantized wire payload bytes (ready for home broadband)
"""
from __future__ import annotations

import json
import math
import struct
from typing import Any

# True underlying regional bias function (unknown to workers):
# residual = +1.80*1 + 0.60*lead_norm - 1.20*sin_h + 0.40*cos_h
TRUE_WEIGHTS = (1.80, 0.60, -1.20, 0.40)


def make_local_samples(worker_seed: int, n: int = 80) -> list[tuple[tuple[float, ...], float]]:
    samples: list[tuple[float, ...], float] = []
    for i in range(n):
        idx = worker_seed * 1000 + i
        lead_norm = ((idx * 37) % 100) / 100.0
        angle = ((idx * 53) % 24) * (2.0 * math.pi / 24.0)
        x = (1.0, lead_norm, math.sin(angle), math.cos(angle))
        noise = (((idx * 17) % 11) - 5) * 0.02
        y = sum(w * xi for w, xi in zip(TRUE_WEIGHTS, x)) + noise
        samples.append((x, y))
    return samples


def mse(weights: list[float], data: list[tuple[tuple[float, ...], float]]) -> float:
    return sum((sum(w * xi for w, xi in zip(weights, x)) - y) ** 2 for x, y in data) / len(data)


def local_sgd(
    start_weights: list[float],
    data: list[tuple[tuple[float, ...], float]],
    *,
    local_steps: int = 50,
    lr: float = 0.08,
) -> list[float]:
    w = list(start_weights)
    n = len(data)
    for step in range(local_steps):
        x, y = data[step % n]
        pred = sum(wi * xi for wi, xi in zip(w, x))
        err = pred - y
        for j in range(len(w)):
            w[j] -= lr * err * x[j]
    return w


def quantize_delta_int16(delta: list[float], scale: float = 10_000.0) -> bytes:
    """Pack pseudo-gradient delta as compact signed int16 array (2 bytes/param)."""
    packed = []
    for d in delta:
        q = max(-32767, min(32767, round(d * scale)))
        packed.append(q)
    return struct.pack(f"<{len(packed)}h", *packed)


def dequantize_delta_int16(payload: bytes, scale: float = 10_000.0) -> list[float]:
    n = len(payload) // 2
    ints = struct.unpack(f"<{n}h", payload)
    return [v / scale for v in ints]


def run_diloco_training(
    *,
    num_workers: int = 4,
    outer_rounds: int = 8,
    local_steps: int = 50,
    outer_lr: float = 0.7,
    outer_momentum: float = 0.6,
) -> dict[str, Any]:
    global_w = [0.0, 0.0, 0.0, 0.0]
    velocity = [0.0, 0.0, 0.0, 0.0]
    worker_data = [make_local_samples(i, n=80) for i in range(num_workers)]
    holdout = make_local_samples(99, n=120)

    initial_mse = mse(global_w, holdout)
    diloco_bytes_total = 0
    # Naive float32 sync every single local step per worker:
    naive_bytes_total = num_workers * outer_rounds * local_steps * len(global_w) * 4

    round_mse = []
    for _ in range(outer_rounds):
        avg_delta = [0.0] * len(global_w)
        for data in worker_data:
            trained = local_sgd(global_w, data, local_steps=local_steps)
            raw_delta = [global_w[j] - trained[j] for j in range(len(global_w))]
            wire = quantize_delta_int16(raw_delta)
            diloco_bytes_total += len(wire)
            rx_delta = dequantize_delta_int16(wire)
            for j in range(len(global_w)):
                avg_delta[j] += rx_delta[j] / num_workers
        # Outer Nesterov-style momentum update on server/pool coordinator.
        for j in range(len(global_w)):
            velocity[j] = outer_momentum * velocity[j] + avg_delta[j]
            global_w[j] -= outer_lr * velocity[j]
        round_mse.append(round(mse(global_w, holdout), 6))

    final_mse = mse(global_w, holdout)
    return {
        "workers": num_workers,
        "outer_rounds": outer_rounds,
        "local_steps_per_round": local_steps,
        "initial_holdout_mse": round(initial_mse, 6),
        "final_holdout_mse": round(final_mse, 6),
        "round_mse": round_mse,
        "learned_weights": [round(x, 3) for x in global_w],
        "true_weights": list(TRUE_WEIGHTS),
        "diloco_bytes_sent": diloco_bytes_total,
        "naive_per_step_float32_bytes": naive_bytes_total,
        "bandwidth_reduction_x": round(naive_bytes_total / max(1, diloco_bytes_total), 1),
    }


if __name__ == "__main__":
    print(json.dumps(run_diloco_training(), indent=2, sort_keys=True))
