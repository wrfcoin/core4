#!/usr/bin/env python3
"""Public regional probability & skill-scorecard report generator (stdlib only).

Turns scored `compute-worker` artifacts into clean Markdown + standalone
printable HTML briefings combining:
  1. Regional p10/p50/p90 forecast summary + 0.1-deg equirectangular SVG map
  2. Verified airport checks scorecard (Dec 18 +8.70%, Dec 20 +4.37% / +4.52%)
  3. Multi-miner ensemble CRPS & anti-clone leave-one-out contribution table
"""
from __future__ import annotations

import html
import json
from pathlib import Path
from typing import Any

VERIFIED_AIRPORT_CHECKS = (
    {
        "target_utc": "2026-12-19 12:00Z",
        "southern_plains_gain": "+8.70% (1.552 vs 1.700 m/s)",
        "all_500_airports_gain": "+8.34% (1.797 vs 1.960 m/s)",
        "note": "First registered +12 h target (issued Dec 19 00:00Z); CPU, AMD Radeon, observations and WRFComp agreed.",
    },
    {
        "target_utc": "2026-12-20 00:00Z",
        "southern_plains_gain": "+4.37% (1.512 vs 1.581 m/s)",
        "all_500_airports_gain": "+4.52%",
        "note": "Captured 17 h 50 min late (within 7-day window; recorded in STATUS.md). CPU, AMD Radeon, observations and WRFComp agreed.",
    },
)


def _fmt_val(variable: str, val: int) -> str:
    unit = "m/s" if variable == "wind_speed_10m" else ("°C" if variable == "temp_2m" else "hPa")
    return f"{val / 100:.2f} {unit}"


def _md_text(value: str) -> str:
    """Keep user/fixture text on a single line and neutralise raw HTML/table chars in Markdown."""
    single = value.replace("\r", " ").replace("\n", " ")
    return single.replace("|", "\\|").replace("<", "&lt;").replace(">", "&gt;")


def _md_code(value: str) -> str:
    single = value.replace("\r", " ").replace("\n", " ").replace("`", "'").replace("|", "\\|")
    return f"`{single}`"


def _build_region_svg(entries: list[dict[str, Any]]) -> str:
    coords: list[tuple[float, float, str]] = []
    seen: set[str] = set()
    for e in entries:
        tile = e["tile"]
        if tile in seen:
            continue
        seen.add(tile)
        lat_s, lon_s = tile.split(",")
        lat, lon = float(lat_s), float(lon_s)
        wind_flag = e["variable"] == "wind_speed_10m" and e["p90"] >= 1_500
        color = "#f97316" if wind_flag else "#38bdf8"
        coords.append((lat, lon, color))
    if not coords:
        return ""

    lats = [c[0] for c in coords]
    lons = [c[1] for c in coords]
    lat_min, lat_max = min(lats) - 0.5, max(lats) + 0.5
    lon_min, lon_max = min(lons) - 0.5, max(lons) + 0.5
    span_x = max(0.5, lon_max - lon_min)
    span_y = max(0.5, lat_max - lat_min)

    circles = []
    for lat, lon, color in coords:
        x = 20 + ((lon - lon_min) / span_x) * 320
        y = 140 - ((lat - lat_min) / span_y) * 120
        label = html.escape(f"{lat:.1f}°, {lon:.1f}°")
        circles.append(
            f'<circle cx="{x:.1f}" cy="{y:.1f}" r="6" fill="{color}" opacity="0.9">'
            f"<title>{label}</title></circle>"
        )
    return (
        '<svg viewBox="0 0 360 160" role="img" aria-label="0.1-degree forecast tile grid" '
        'style="width:100%;max-width:520px;background:#0f172a;border-radius:8px;border:1px solid #334155">'
        + "".join(circles)
        + "</svg>"
    )


def _check_matching_job_id(artifact: dict[str, Any], score_report: dict[str, Any]) -> None:
    art_job = artifact.get("job_id")
    score_job = score_report.get("job_id")
    if not art_job or not score_job or art_job != score_job:
        raise ValueError(f"JOB_ID_MISMATCH: artifact={art_job!r} != score_report={score_job!r}")


def generate_report_markdown(
    artifact: dict[str, Any],
    score_report: dict[str, Any],
    *,
    title: str = "WRFCoin Regional Probabilistic Briefing",
) -> str:
    _check_matching_job_id(artifact, score_report)
    entries = artifact["entries"]
    severe_wind = [e for e in entries if e["variable"] == "wind_speed_10m" and e["p90"] >= 1_500]

    lines = [
        f"# {_md_text(title)}",
        "",
        f"- **Job ID:** {_md_code(str(score_report['job_id']))}",
        f"- **Backend:** {_md_code(str(artifact['backend']))} · **Ensemble members:** {artifact['ensemble_members']}",
        f"- **Ensemble CRPS (integer ×10,000, lower is better):** `{score_report['ensemble_crps_scaled']}`",
        f"- **Regime multiplier:** `{score_report['multiplier_bps']} bps` (`{score_report['multiplier_bps'] / 10_000:.2f}×`, capped at `3.00×`)",
        f"- **High-wind tiles (`p90 >= 15.00 m/s`):** {len(severe_wind)} of {len(entries)} entries",
        "",
        "## 1. Verified Public Airport Checks (Real Data)",
        "",
        "> *Honest note: Two registered targets are not proof of lasting skill.*",
        "",
        "| Target UTC | 73 Southern Plains Airports | All 500 Airports | Notes |",
        "|---|---|---|---|",
    ]
    for row in VERIFIED_AIRPORT_CHECKS:
        lines.append(
            f"| {row['target_utc']} | {row['southern_plains_gain']} | {row['all_500_airports_gain']} | {row['note']} |"
        )

    lines += [
        "",
        "## 2. Regional Quantile Forecast (`p10 / p50 / p90`, `0.1°` Grid)",
        "",
        "| Tile | Lead (h) | Variable | p10 | p50 | p90 |",
        "|---|---:|---|---:|---:|---:|",
    ]
    for e in entries[:24]:
        lines.append(
            f"| {_md_code(str(e['tile']))} | +{e['lead_h']} | {_md_code(str(e['variable']))} | "
            f"{_fmt_val(e['variable'], e['p10'])} | {_fmt_val(e['variable'], e['p50'])} | {_fmt_val(e['variable'], e['p90'])} |"
        )

    lines += [
        "",
        "## 3. Multi-Miner Ensemble & Anti-Clone Scorecard",
        "",
        "| Miner | Matched Obs | Mean CRPS (×10k) | Clone Group | Marginal Gain | Multiplier | Weighted Points |",
        "|---|---:|---:|---:|---:|---:|---:|",
    ]
    for r in score_report["results"]:
        lines.append(
            f"| `{r['miner_id']}` | {r['matched_obs']} | {r['mean_crps_scaled']} | "
            f"{r['clone_group_size']} | {r['marginal_improvement_scaled']} | "
            f"{r['multiplier_bps'] / 10_000:.2f}× | {r['weighted_points']} |"
        )

    lines += [
        "",
        "---",
        "*Prototype briefing (Phase 0 off-chain). Quantile forecast values are synthetic unless marked as verified airport checks.*",
    ]
    return "\n".join(lines) + "\n"


def generate_report_html(
    artifact: dict[str, Any],
    score_report: dict[str, Any],
    *,
    title: str = "WRFCoin Regional Probabilistic Briefing",
) -> str:
    _check_matching_job_id(artifact, score_report)
    esc = html.escape
    entries = artifact["entries"]
    svg = _build_region_svg(entries)

    check_rows = "".join(
        f"<tr><td>{esc(r['target_utc'])}</td><td>{esc(r['southern_plains_gain'])}</td>"
        f"<td>{esc(r['all_500_airports_gain'])}</td><td>{esc(r['note'])}</td></tr>"
        for r in VERIFIED_AIRPORT_CHECKS
    )
    forecast_rows = "".join(
        f"<tr><td><code>{esc(e['tile'])}</code></td><td>+{int(e['lead_h'])}h</td>"
        f"<td><code>{esc(e['variable'])}</code></td>"
        f"<td>{esc(_fmt_val(e['variable'], e['p10']))}</td>"
        f"<td>{esc(_fmt_val(e['variable'], e['p50']))}</td>"
        f"<td>{esc(_fmt_val(e['variable'], e['p90']))}</td></tr>"
        for e in entries[:24]
    )
    miner_rows = "".join(
        f"<tr><td><code>{esc(r['miner_id'])}</code></td><td>{int(r['matched_obs'])}</td>"
        f"<td>{int(r['mean_crps_scaled'])}</td><td>{int(r['clone_group_size'])}</td>"
        f"<td>{int(r['marginal_improvement_scaled'])}</td>"
        f"<td>{r['multiplier_bps'] / 10_000:.2f}&times;</td><td><b>{int(r['weighted_points'])}</b></td></tr>"
        for r in score_report["results"]
    )
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>{esc(title)}</title>
<style>
  body {{ font-family: system-ui, -apple-system, sans-serif; max-width: 920px; margin: 24px auto; padding: 0 16px; color: #0f172a; line-height: 1.45; }}
  table {{ width: 100%; border-collapse: collapse; margin: 12px 0 20px; font-size: 14px; }}
  th, td {{ border: 1px solid #cbd5e1; padding: 6px 8px; text-align: left; }}
  th {{ background: #f1f5f9; }}
  .note {{ background: #f8fafc; border-left: 4px solid #0284c7; padding: 10px 12px; font-size: 13px; }}
  code {{ background: #f1f5f9; padding: 1px 4px; border-radius: 3px; }}
  footer {{ color: #64748b; font-size: 12px; margin-top: 24px; border-top: 1px solid #e2e8f0; padding-top: 8px; }}
</style>
</head>
<body>
  <h1>{esc(title)}</h1>
  <p>
    <strong>Job:</strong> <code>{esc(score_report['job_id'])}</code> &middot;
    <strong>Backend:</strong> <code>{esc(artifact['backend'])}</code> &middot;
    <strong>Ensemble CRPS:</strong> <code>{int(score_report['ensemble_crps_scaled'])}</code> &middot;
    <strong>Multiplier:</strong> <code>{score_report['multiplier_bps'] / 10_000:.2f}&times;</code>
  </p>

  <h2>1. Verified Public Airport Checks (Real Data)</h2>
  <p class="note">Two registered targets are not proof of lasting skill.</p>
  <table>
    <thead><tr><th>Target UTC</th><th>73 Southern Plains Airports</th><th>All 500 Airports</th><th>Notes</th></tr></thead>
    <tbody>{check_rows}</tbody>
  </table>

  <h2>2. Regional Quantile Forecast (p10 / p50 / p90, 0.1&deg; Grid)</h2>
  {svg}
  <table>
    <thead><tr><th>Tile</th><th>Lead</th><th>Variable</th><th>p10</th><th>p50</th><th>p90</th></tr></thead>
    <tbody>{forecast_rows}</tbody>
  </table>

  <h2>3. Multi-Miner Ensemble &amp; Anti-Clone Scorecard</h2>
  <table>
    <thead><tr><th>Miner</th><th>Obs</th><th>Mean CRPS (&times;10k)</th><th>Clones</th><th>Marginal</th><th>Mult.</th><th>Points</th></tr></thead>
    <tbody>{miner_rows}</tbody>
  </table>

  <footer>Prototype briefing (Phase 0 off-chain). Forecast quantiles are synthetic unless labelled as verified airport checks.</footer>
</body>
</html>
"""


def write_reports(artifact_path: Path, score_json_path: Path, out_dir: Path, *, title: str | None = None) -> tuple[Path, Path]:
    artifact = json.loads(artifact_path.read_text(encoding="utf-8"))
    score_report = json.loads(score_json_path.read_text(encoding="utf-8"))
    _check_matching_job_id(artifact, score_report)
    import worker as _worker

    job_id = _worker.validate_path_segment(score_report["job_id"], "job_id")
    kwargs = {"title": title} if title else {}
    # Render both formats in memory before writing either file so a failure
    # producing the second report never leaves an updated/stale companion pair.
    md_text = generate_report_markdown(artifact, score_report, **kwargs)
    html_text = generate_report_html(artifact, score_report, **kwargs)

    out_dir.mkdir(parents=True, exist_ok=True)
    md_path = out_dir / f"{job_id}.report.md"
    html_path = out_dir / f"{job_id}.report.html"
    md_tmp = out_dir / f".{job_id}.report.md.tmp"
    html_tmp = out_dir / f".{job_id}.report.html.tmp"
    md_tmp.write_text(md_text, encoding="utf-8")
    html_tmp.write_text(html_text, encoding="utf-8")
    md_tmp.replace(md_path)
    html_tmp.replace(html_path)
    return md_path, html_path
