"""Offline tests for scorer_job (no network, no keys, nothing signed).

Run: python -m unittest discover -s tools/forecast-kit/tests -v
The end-to-end tests need the scorer binary (cargo build -p wrfcoin-forecast-score --bin forecast-score-batch);
point FORECAST_SCORER_BIN at it, or they look in $CARGO_TARGET_DIR/debug and skip when it is absent.
"""

import contextlib
import importlib.util
import io
import json
import os
import shutil
import stat
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
spec = importlib.util.spec_from_file_location("scorer_job", os.path.join(HERE, "..", "scorer_job.py"))
job = importlib.util.module_from_spec(spec)
spec.loader.exec_module(job)
import scorer_fixtures as fx  # noqa: E402


def scorer_bin():
    candidates = [os.environ.get("FORECAST_SCORER_BIN", "")]
    for root in (os.environ.get("CARGO_TARGET_DIR", ""), os.path.join(HERE, "..", "..", "..", "target")):
        if root:
            candidates.append(os.path.join(root, "debug", "forecast-score-batch"))
    return next((c for c in candidates if c and os.access(c, os.X_OK)), None)


BIN = scorer_bin()
ENABLED = {"FORECAST_SIGNER_ENABLED": "1"}


class TruthIgnoresDisplayValues(unittest.TestCase):
    """Humidity recovered for display is not scoring truth: the scorer's request must be byte-identical
    whether or not the node and the public API send it. Scoring on it is a separate, dated decision."""

    VALID = 1_790_000_000 // 3600 * 3600 + 1800
    ISSUED = VALID - 6 * 3600

    def request_for(self, source, with_display):
        hours = [h * 3600 for h in range(self.ISSUED // 3600 - 24, self.VALID // 3600 + 1)]
        reveal = {"problems": [], "record": {"commit_id": "c1", "forecaster": "f1", "station_id": "station"},
                  "manifest": {"horizon_hours": 6},
                  "data": {"station_id": "station", "issued_at": self.ISSUED, "valid_at": self.VALID,
                           "values": {"temperature_c": 12.5, "pressure_hpa": 1012.0, "humidity_pct": 70.0}}}

        def fake_get(url, bearer_env=None, timeout=60):
            if source == "public":
                return {"observations": [
                    {"observedAt": t + 60, "temperatureC": 10.0 + i % 5, "pressureHpa": 1010.0 + i % 3, "humidityPct": None,
                     **({"displayHumidityPct": 61.0, "displayDewpointC": 3.0} if with_display else {})}
                    for i, t in enumerate(hours)]}
            if url.endswith("/network/info"):
                return {"chain_height": 10}
            if "/chain/blocks" in url:
                return {"data": {"blocks": []}}
            return {"data": {"has_more": False, "next_after": 10, "next_offset": 0, "items": [
                {"observed_at": t + 60, "values": {"temperature_c": 10.0 + i % 5, "pressure_hpa": 1010.0 + i % 3,
                                                   "humidity_percent": None, "dewpoint_c": None},
                 **({"display_values": {"humidity_percent": 61.0, "dewpoint_c": 3.0}} if with_display else {})}
                for i, t in enumerate(hours)]}}

        with tempfile.TemporaryDirectory() as tmp, contextlib.redirect_stderr(io.StringIO()):
            original, job.kit.http_get_json = job.kit.http_get_json, fake_get
            try:
                rows = (job.kit.fetch_public("http://example.invalid", "station") if source == "public"
                        else job.kit.fetch_node("http://example.invalid", "station", 48, "READER", 0, 5))
            finally:
                job.kit.http_get_json = original
            stored = {}
            job.kit.merge_rows(stored, rows)
            job.kit.save_store(job.kit.store_path(tmp, "station"), stored)
            request, skipped = job.build_request([reveal], tmp, "rmse_sigma", 1)
        self.assertEqual(skipped, {})
        return json.dumps(request, sort_keys=True)

    def test_both_sources_give_the_same_request_with_and_without_display_values(self):
        for source in ("node", "public"):
            before = self.request_for(source, with_display=False)
            self.assertEqual(before, self.request_for(source, with_display=True), source)
            self.assertEqual(sorted(json.loads(before)["forecasts"][0]["variables"]), ["pressure_hpa", "temperature_c"], source)


class PhoneFiller(unittest.TestCase):
    """A phone's temperature, humidity, wind and rain count unless all four are 0."""

    PHONE, WEATHER = "mob-example0000000000000001", "PWS-EXAMPLE-01"
    ZERO = {"temperature_c": 0.0, "humidity_percent": 0.0, "wind_speed_ms": 0.0, "precipitation_mm": 0.0, "pressure_hpa": 1012.0}
    ALL = ["humidity_pct", "pressure_hpa", "temperature_c"]

    def fetched(self, station, values=None, **extra):
        def fake_get(url, bearer_env=None, timeout=60):
            if url.endswith("/network/info"):
                return {"chain_height": 10}
            if "/chain/blocks" in url:
                return {"data": {"blocks": []}}
            return {"data": {"has_more": False, "items": [{"observed_at": 60, "values": {**self.ZERO, **(values or {})}, **extra}]}}
        original, job.kit.http_get_json = job.kit.http_get_json, fake_get
        try:
            with contextlib.redirect_stderr(io.StringIO()):
                return sorted(job.kit.fetch_node("http://example.invalid", station, 1, "READER", 0, 5)[0][1])
        finally:
            job.kit.http_get_json = original

    def test_all_zero_from_a_phone_leaves_only_pressure(self):
        self.assertEqual(self.fetched(self.PHONE), ["pressure_hpa"])
        self.assertEqual(self.fetched(self.PHONE, phone_filler=True), ["pressure_hpa"])
        today = {"humidity_percent": None, "wind_speed_ms": None, "precipitation_mm": None}
        self.assertEqual(self.fetched(self.PHONE, today), ["pressure_hpa"])

    def test_a_phone_that_measured_counts(self):
        for values in ({"temperature_c": 12.3}, {"humidity_percent": 71.0}, {"wind_speed_ms": 0.4}, {"precipitation_mm": 0.2}):
            self.assertEqual(self.fetched(self.PHONE, values), self.ALL, values)
        self.assertEqual(self.fetched(self.PHONE, phone_filler=False), self.ALL)

    def test_a_weather_station_is_never_affected(self):
        self.assertEqual(self.fetched(self.WEATHER), self.ALL)
        self.assertEqual(self.fetched(self.WEATHER, phone_filler=True), self.ALL)


class Gates(unittest.TestCase):
    def test_switched_off_without_the_enable_flag(self):
        for env in ({}, {"FORECAST_SIGNER_ENABLED": "0", "SKILL_DEFINITION": "rmse_sigma"}, {"FORECAST_SIGNER_ENABLED": "true"}):
            with self.assertRaises(job.Refusal) as ctx:
                job.check_env(env)
            self.assertEqual(ctx.exception.code, job.EXIT_DISABLED)

    def test_no_default_skill_definition(self):
        for value in (None, "", "rmse", "MAE_CLIM", "default"):
            env = dict(ENABLED)
            if value is not None:
                env["SKILL_DEFINITION"] = value
            with self.assertRaises(job.Refusal) as ctx:
                job.check_env(env)
            self.assertEqual(ctx.exception.code, job.EXIT_CONFIG)
        for value in job.SKILL_DEFINITIONS:
            self.assertEqual(job.check_env({**ENABLED, "SKILL_DEFINITION": value}), value)

    def test_key_binding_must_be_active_for_the_next_block(self):
        self.assertTrue(job.key_binding_active(fx.node_status(True)))
        self.assertFalse(job.key_binding_active(fx.node_status(False)))
        self.assertFalse(job.key_binding_active(fx.node_status(True, known=False)))
        self.assertFalse(job.key_binding_active({"scheduled": {"entries": []}}))
        self.assertFalse(job.key_binding_active({}))


class AntiGamingConfig(unittest.TestCase):
    def test_off_by_default_and_strictly_parsed(self):
        self.assertFalse(job.anti_gaming_config({})["enabled"])
        self.assertTrue(job.anti_gaming_config({"FORECAST_ANTI_GAMING": "1"})["enabled"])
        for bad in ({"FORECAST_ANTI_GAMING": "yes"}, {"FORECAST_COPY_TOLERANCE": "[1]"},
                    {"FORECAST_COPY_TOLERANCE": '{"temperature_c": -1}'}):
            with self.assertRaises(job.Refusal):
                job.anti_gaming_config(bad)
        cfg = job.anti_gaming_config({"FORECAST_ANTI_GAMING": "1", "FORECAST_COPY_TOLERANCE": '{"temperature_c": 0.2}'})
        self.assertEqual(cfg["copy_tolerance"]["temperature_c"], 0.2)
        self.assertEqual(cfg["copy_tolerance"]["pressure_hpa"], job.DEFAULT_COPY_TOLERANCE["pressure_hpa"])

    def test_rejects_nonfinite_bool_and_string_tolerances(self):
        for raw in (
            '{"temperature_c": Infinity}',
            '{"temperature_c": -Infinity}',
            '{"temperature_c": NaN}',
            '{"temperature_c": true}',
            '{"temperature_c": "0.2"}',
            '{"": 0.1}',
            '[]',
            '"x"',
        ):
            with self.assertRaises(job.Refusal, msg=raw):
                job.anti_gaming_config({"FORECAST_ANTI_GAMING": "1", "FORECAST_COPY_TOLERANCE": raw})


class Hardening(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        with contextlib.redirect_stdout(io.StringIO()):
            self.index = fx.build(self.tmp, job.kit)
        self.status = os.path.join(self.tmp, "status.json")
        with open(self.status, "w") as fh:
            json.dump(fx.node_status(True), fh)

    def tearDown(self):
        shutil.rmtree(self.tmp)

    def valid_dir(self):
        return os.path.join(self.tmp, "reveals", next(n for n, (s, st) in self.index.items() if s == "skilled" and st == "fcst-cell-a"))

    def copy_reveal(self, name):
        dst = os.path.join(self.tmp, "copy-" + name)
        shutil.copytree(self.valid_dir(), dst)
        cpath = os.path.join(dst, "commit.json")
        with open(cpath) as fh:
            rec = json.load(fh)
        rec["files"] = {"data": os.path.join(dst, "data.json"), "manifest": os.path.join(dst, "manifest.json")}
        with open(cpath, "w") as fh:
            json.dump(rec, fh)
        return dst

    def test_load_reveal_rejects_blank_nonce_nonfinite_values_and_horizon_mismatch(self):
        cases = []
        # blank nonce
        d = self.copy_reveal("blank-nonce")
        with open(os.path.join(d, "commit.json")) as fh:
            rec = json.load(fh)
        rec["nonce"] = "   "
        with open(os.path.join(d, "commit.json"), "w") as fh:
            json.dump(rec, fh)
        cases.append((d, "nonce"))

        # NaN in data.values
        d = self.copy_reveal("nan-val")
        with open(os.path.join(d, "data.json")) as fh:
            data = json.load(fh)
        data["values"]["temperature_c"] = float("nan")
        with open(os.path.join(d, "data.json"), "w") as fh:
            json.dump(data, fh)
        cases.append((d, "finite"))

        # bool in data.values
        d = self.copy_reveal("bool-val")
        with open(os.path.join(d, "data.json")) as fh:
            data = json.load(fh)
        data["values"]["temperature_c"] = True
        with open(os.path.join(d, "data.json"), "w") as fh:
            json.dump(data, fh)
        cases.append((d, "finite number"))

        # horizon_hours mismatch (valid_at - issued_at != horizon * 3600)
        d = self.copy_reveal("horizon-mismatch")
        with open(os.path.join(d, "commit.json")) as fh:
            rec = json.load(fh)
        with open(os.path.join(d, "data.json")) as fh:
            data = json.load(fh)
        with open(os.path.join(d, "manifest.json")) as fh:
            manifest = json.load(fh)
        manifest["horizon_hours"] = 12
        with open(os.path.join(d, "manifest.json"), "w") as fh:
            fh.write(job.kit.canonical_struct_json(manifest) + "\n")
        rec["manifest_digest"] = job.kit.manifest_digest(manifest)
        with open(os.path.join(d, "commit.json"), "w") as fh:
            json.dump(rec, fh)
        cases.append((d, "horizon_hours"))

        # timestamp != issued_at
        d = self.copy_reveal("ts-mismatch")
        with open(os.path.join(d, "commit.json")) as fh:
            rec = json.load(fh)
        with open(os.path.join(d, "data.json")) as fh:
            data = json.load(fh)
        rec["timestamp"] = data["issued_at"] - 3600
        rec["commit_id"] = job.kit.compute_commit_id(data, rec["nonce"], rec["station_id"], rec["timestamp"])
        with open(os.path.join(d, "commit.json"), "w") as fh:
            json.dump(rec, fh)
        cases.append((d, "issued_at"))

        # unsorted input_variables
        d = self.copy_reveal("unsorted-input-vars")
        with open(os.path.join(d, "commit.json")) as fh:
            rec = json.load(fh)
        with open(os.path.join(d, "manifest.json")) as fh:
            manifest = json.load(fh)
        manifest["input_variables"] = list(reversed(manifest["input_variables"]))
        with open(os.path.join(d, "manifest.json"), "w") as fh:
            fh.write(job.kit.canonical_struct_json(manifest) + "\n")
        rec["manifest_digest"] = job.kit.manifest_digest(manifest)
        with open(os.path.join(d, "commit.json"), "w") as fh:
            json.dump(rec, fh)
        cases.append((d, "input_variables"))

        for d, needle in cases:
            problems = job.load_reveal(d)["problems"]
            self.assertTrue(any(needle in p for p in problems), (d, needle, problems))

    def test_load_reference_forecasts_rejects_malformed_or_nonfinite_values(self):
        path = os.path.join(self.tmp, "refs.json")
        for raw in (
            '[]',
            '{"s1": []}',
            '{"s1": {"100": []}}',
            '{"s1": {"100": {"temperature_c": NaN}}}',
            '{"s1": {"100": {"temperature_c": [1.0, Infinity]}}}',
            '{"s1": {"100": {"temperature_c": true}}}',
            '{"s1": {"100": {"temperature_c": "1.0"}}}',
        ):
            with open(path, "w") as fh:
                fh.write(raw)
            with self.assertRaises(job.Refusal, msg=raw):
                job.load_reference_forecasts(path)

    def test_duplicate_valid_commit_id_is_refused_ambiguously(self):
        r1 = job.load_reveal(self.valid_dir())
        dup_dir = self.copy_reveal("dup-forecaster")
        cpath = os.path.join(dup_dir, "commit.json")
        with open(cpath) as fh:
            rec = json.load(fh)
        # commit_id does not bind forecaster, so both pass load_reveal cleanly
        rec["forecaster"] = fx.address("different-forecaster")
        with open(cpath, "w") as fh:
            json.dump(rec, fh)
        r2 = job.load_reveal(dup_dir)
        self.assertEqual(r1["problems"], [])
        self.assertEqual(r2["problems"], [])
        self.assertEqual(r1["record"]["commit_id"], r2["record"]["commit_id"])
        request, skipped = job.build_request([r1, r2], os.path.join(self.tmp, "obs"), "mae_clim", 3)
        self.assertEqual(request["forecasts"], [])
        self.assertIn(r1["record"]["commit_id"], skipped)
        self.assertTrue(any("duplicate commit_id" in p for p in skipped[r1["record"]["commit_id"]]))

    def test_truth_inputs_skips_corrupt_store_without_imputing(self):
        reveal = job.load_reveal(self.valid_dir())
        bad_obs = os.path.join(self.tmp, "bad-obs")
        os.makedirs(bad_obs, exist_ok=True)
        path = job.kit.store_path(bad_obs, reveal["data"]["station_id"])
        with open(path, "w") as fh:
            fh.write('{"observed_at": ' + str(reveal["data"]["issued_at"] - 3600) + ', "values": {"temperature_c": NaN}}\n')
        variables, notes = job.truth_inputs(reveal, bad_obs)
        self.assertEqual(variables, {})
        self.assertTrue(any("invalid observation store data" in n for n in notes), notes)

    def test_run_rejects_bad_cap_invalid_metrics_and_unknown_commit_id(self):
        args_base = [
            "--reveals", os.path.join(self.tmp, "reveals"),
            "--observations", os.path.join(self.tmp, "obs"),
            "--node-status-file", self.status,
            "--out", os.path.join(self.tmp, "out"),
            "--chain-id", "fixture", "--network-id", "fixture", "--dry-run",
        ]
        fake = os.path.join(self.tmp, "fake-scorer")
        with open(fake, "w") as fh:
            fh.write(f"#!{sys.executable}\nimport json, sys\nreq = json.load(sys.stdin)\n"
                     "mode = sys.argv[1] if len(sys.argv) > 1 else 'bad_skill'\n"
                     "f0 = req['forecasts'][0]['commit_id']\n"
                     "cid = 'unknown-id' if mode == 'unknown' else f0\n"
                     "metrics = {'mae': 1.0, 'rmse': 1.0, 'bias': 0.0, 'skill_score': 1.5}\n"
                     "if mode == 'neg_mae': metrics['mae'] = -0.1\n"
                     "if mode == 'missing_rmse': del metrics['rmse']\n"
                     "if mode == 'bool_skill': metrics['skill_score'] = True\n"
                     "print(json.dumps({'forecasts': [{'commit_id': cid, 'score': {'metrics': metrics}, "
                     "'decision': {'selected': True, 'reason': 'selected'}}]}))\n")
        os.chmod(fake, os.stat(fake).st_mode | stat.S_IXUSR)

        env = {**ENABLED, "SKILL_DEFINITION": "mae_clim"}
        with self.assertRaises(job.Refusal):
            job.run(job.parser().parse_args([*args_base, "--scorer-bin", fake, "--cap-per-cell-lead", "-1"]), env)

        for mode in ("bad_skill", "neg_mae", "missing_rmse", "bool_skill", "unknown"):
            wrapper = os.path.join(self.tmp, f"wrap-{mode}")
            with open(wrapper, "w") as fh:
                fh.write(f"#!/bin/sh\nexec {fake!r} {mode}\n")
            os.chmod(wrapper, os.stat(wrapper).st_mode | stat.S_IXUSR)
            with self.assertRaises(job.Refusal, msg=mode):
                job.run(job.parser().parse_args([*args_base, "--scorer-bin", wrapper]), env)
        self.assertFalse(os.path.exists(os.path.join(self.tmp, "out", "summary.json")))

    def test_run_rejects_string_selected_and_duplicate_response_ids_without_signing(self):
        sign_log = os.path.join(self.tmp, "sign-calls.jsonl")
        fake_cli = os.path.join(self.tmp, "fake-cli")
        with open(fake_cli, "w") as fh:
            fh.write(f"#!{sys.executable}\nimport json, sys\nopen({sign_log!r}, 'a').write(json.dumps(sys.argv[1:]) + '\\n')\n")
        os.chmod(fake_cli, os.stat(fake_cli).st_mode | stat.S_IXUSR)

        fake_scorer = os.path.join(self.tmp, "fake-scorer-resp")
        with open(fake_scorer, "w") as fh:
            fh.write(f"#!{sys.executable}\nimport json, sys\nreq = json.load(sys.stdin)\n"
                     "mode = sys.argv[1]\n"
                     "f0 = req['forecasts'][0]['commit_id']\n"
                     "good = {'mae': 0.5, 'rmse': 0.5, 'bias': 0.0, 'skill_score': 0.6}\n"
                     "if mode == 'string_false':\n"
                     "    items = [{'commit_id': f0, 'score': {'metrics': good}, "
                     "'decision': {'selected': 'false', 'reason': 'selected'}}]\n"
                     "else:\n"
                     "    items = [{'commit_id': f0, 'score': {'metrics': good}, "
                     "'decision': {'selected': True, 'reason': 'selected'}}] * 2\n"
                     "print(json.dumps({'forecasts': items}))\n")
        os.chmod(fake_scorer, os.stat(fake_scorer).st_mode | stat.S_IXUSR)

        args_base = [
            "--reveals", os.path.join(self.tmp, "reveals"),
            "--observations", os.path.join(self.tmp, "obs"),
            "--node-status-file", self.status,
            "--out", os.path.join(self.tmp, "out-sign"),
            "--chain-id", "fixture", "--network-id", "fixture",
            "--cli", fake_cli,
        ]
        env = {**ENABLED, "SKILL_DEFINITION": "mae_clim"}
        for mode in ("string_false", "duplicate_id"):
            wrapper = os.path.join(self.tmp, f"wrap-{mode}")
            with open(wrapper, "w") as fh:
                fh.write(f"#!/bin/sh\nexec {fake_scorer!r} {mode}\n")
            os.chmod(wrapper, os.stat(wrapper).st_mode | stat.S_IXUSR)
            with self.assertRaises(job.Refusal, msg=mode):
                job.run(job.parser().parse_args([*args_base, "--scorer-bin", wrapper]), env)
        self.assertFalse(os.path.exists(sign_log))
        self.assertFalse(os.path.exists(os.path.join(self.tmp, "out-sign", "summary.json")))

    def test_run_rejects_non_finite_extra_score_field_on_second_item_without_signing(self):
        sign_log = os.path.join(self.tmp, "sign-calls-extra.jsonl")
        fake_cli = os.path.join(self.tmp, "fake-cli-extra")
        with open(fake_cli, "w") as fh:
            fh.write(f"#!{sys.executable}\nimport json, sys\nopen({sign_log!r}, 'a').write(json.dumps(sys.argv[1:]) + '\\n')\n")
        os.chmod(fake_cli, os.stat(fake_cli).st_mode | stat.S_IXUSR)

        fake_scorer = os.path.join(self.tmp, "fake-scorer-extra")
        with open(fake_scorer, "w") as fh:
            fh.write(f"#!{sys.executable}\nimport json, sys\nreq = json.load(sys.stdin)\n"
                     "f0 = req['forecasts'][0]['commit_id']\n"
                     "f1 = req['forecasts'][1]['commit_id']\n"
                     "good = {'mae': 0.5, 'rmse': 0.5, 'bias': 0.0, 'skill_score': 0.6}\n"
                     "items = [\n"
                     "    {'commit_id': f0, 'score': {'metrics': good}, "
                     "'decision': {'selected': True, 'reason': 'selected'}},\n"
                     "    {'commit_id': f1, 'score': {'metrics': good, 'extra': 1e400}, "
                     "'decision': {'selected': True, 'reason': 'selected'}},\n"
                     "]\n"
                     "print(json.dumps({'forecasts': items}))\n")
        os.chmod(fake_scorer, os.stat(fake_scorer).st_mode | stat.S_IXUSR)

        out_dir = os.path.join(self.tmp, "out-extra")
        args = job.parser().parse_args([
            "--reveals", os.path.join(self.tmp, "reveals"),
            "--observations", os.path.join(self.tmp, "obs"),
            "--node-status-file", self.status,
            "--out", out_dir,
            "--chain-id", "fixture", "--network-id", "fixture",
            "--scorer-bin", fake_scorer,
            "--cli", fake_cli,
        ])
        with self.assertRaises(job.Refusal):
            job.run(args, {**ENABLED, "SKILL_DEFINITION": "mae_clim"})
        self.assertFalse(os.path.exists(sign_log))
        self.assertFalse(os.path.exists(out_dir))

    def test_run_rejects_non_finite_decision_reason_on_second_item_without_signing(self):
        sign_log = os.path.join(self.tmp, "sign-calls-reason.jsonl")
        fake_cli = os.path.join(self.tmp, "fake-cli-reason")
        with open(fake_cli, "w") as fh:
            fh.write(f"#!{sys.executable}\nimport json, sys\nopen({sign_log!r}, 'a').write(json.dumps(sys.argv[1:]) + '\\n')\n")
        os.chmod(fake_cli, os.stat(fake_cli).st_mode | stat.S_IXUSR)

        fake_scorer = os.path.join(self.tmp, "fake-scorer-reason")
        with open(fake_scorer, "w") as fh:
            fh.write(f"#!{sys.executable}\nimport json, sys\nreq = json.load(sys.stdin)\n"
                     "f0 = req['forecasts'][0]['commit_id']\n"
                     "f1 = req['forecasts'][1]['commit_id']\n"
                     "good = {'mae': 0.5, 'rmse': 0.5, 'bias': 0.0, 'skill_score': 0.6}\n"
                     "items = [\n"
                     "    {'commit_id': f0, 'score': {'metrics': good}, "
                     "'decision': {'selected': True, 'reason': 'selected'}},\n"
                     "    {'commit_id': f1, 'score': {'metrics': good}, "
                     "'decision': {'selected': True, 'reason': 1e400}},\n"
                     "]\n"
                     "print(json.dumps({'forecasts': items}))\n")
        os.chmod(fake_scorer, os.stat(fake_scorer).st_mode | stat.S_IXUSR)

        out_dir = os.path.join(self.tmp, "out-reason")
        args = job.parser().parse_args([
            "--reveals", os.path.join(self.tmp, "reveals"),
            "--observations", os.path.join(self.tmp, "obs"),
            "--node-status-file", self.status,
            "--out", out_dir,
            "--chain-id", "fixture", "--network-id", "fixture",
            "--scorer-bin", fake_scorer,
            "--cli", fake_cli,
        ])
        with self.assertRaises(job.Refusal):
            job.run(args, {**ENABLED, "SKILL_DEFINITION": "mae_clim"})
        self.assertFalse(os.path.exists(sign_log))
        self.assertFalse(os.path.exists(out_dir))


class Fixture(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        with contextlib.redirect_stdout(io.StringIO()):
            self.index = fx.build(self.tmp, job.kit)
        self.status = os.path.join(self.tmp, "status.json")
        self.write_status(True)
        self.references = os.path.join(self.tmp, "references.json")
        fx.write_reference_forecasts(self.references)

    def tearDown(self):
        shutil.rmtree(self.tmp)

    def write_status(self, active):
        with open(self.status, "w") as fh:
            json.dump(fx.node_status(active), fh)

    def args(self, *extra):
        return job.parser().parse_args([
            "--reveals", os.path.join(self.tmp, "reveals"), "--observations", os.path.join(self.tmp, "obs"),
            "--node-status-file", self.status, "--out", os.path.join(self.tmp, "out"),
            "--chain-id", "fixture", "--network-id", "fixture", *extra])

    def run_job(self, env, *extra):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = job.run(self.args(*extra), env)
        with open(os.path.join(self.tmp, "out", "summary.json")) as fh:
            return code, json.load(fh), out.getvalue()


class Records(Fixture):
    def test_reveal_records_are_checked_against_their_own_files(self):
        problems = {name: job.load_reveal(os.path.join(self.tmp, "reveals", name))["problems"] for name in self.index}
        for name, (strategy, _) in self.index.items():
            if strategy == "tampered":
                self.assertTrue(any("commit_id" in p for p in problems[name]), problems[name])
            elif strategy == "label":
                self.assertTrue(any("20-byte address" in p for p in problems[name]), problems[name])
            else:
                self.assertEqual(problems[name], [], name)

    def test_truth_and_window_come_from_the_scorer_store(self):
        name = next(n for n, (s, st) in self.index.items() if s == "skilled" and st == "fcst-cell-a")
        reveal = job.load_reveal(os.path.join(self.tmp, "reveals", name))
        variables, notes = job.truth_inputs(reveal, os.path.join(self.tmp, "obs"))
        self.assertEqual(notes, [])
        self.assertEqual(sorted(variables), sorted(fx.VARIABLES))
        truth = fx.truth_series("fcst-cell-a", fx.ISSUE_HOUR + fx.HORIZON)
        for var, entry in variables.items():
            self.assertAlmostEqual(entry["truth"], truth[var])
            self.assertEqual(entry["window"], fx.window_values("fcst-cell-a")[var])

    def test_refuses_before_reading_anything_when_binding_is_inactive(self):
        self.write_status(False)
        with self.assertRaises(job.Refusal) as ctx:
            job.run(self.args("--dry-run"), {**ENABLED, "SKILL_DEFINITION": "mae_clim"})
        self.assertEqual(ctx.exception.code, job.EXIT_BINDING)
        self.assertFalse(os.path.exists(os.path.join(self.tmp, "out")))


@unittest.skipUnless(BIN, "forecast-score-batch not built")
class EndToEnd(Fixture):
    def decisions(self, summary):
        by_dir = {}
        for name in self.index:
            with open(os.path.join(self.tmp, "reveals", name, "commit.json")) as fh:
                by_dir[json.load(fh)["commit_id"]] = name
        return {by_dir[f["commit_id"]]: f for f in summary["forecasts"]}, {by_dir[c]: p for c, p in summary["skipped"].items()}

    def test_dry_run_scores_under_each_definition_and_signs_nothing(self):
        for definition in job.SKILL_DEFINITIONS:
            code, summary, printed = self.run_job({**ENABLED, "SKILL_DEFINITION": definition}, "--dry-run", "--scorer-bin", BIN)
            self.assertEqual(code, 0)
            self.assertIn("dry run: nothing signed", printed)
            self.assertEqual(summary["skill_definition"], definition)
            decided, skipped = self.decisions(summary)
            self.assertEqual(sorted(self.index[n][0] for n in skipped), ["label", "tampered"])
            dup = next(n for n in decided if self.index[n][0] == "skilled_dup")
            self.assertEqual(decided[dup]["decision"], "forecaster_already_selected")
            for name, entry in decided.items():
                receipt = os.path.join(self.tmp, "out", entry["commit_id"], "receipt.json")
                self.assertFalse(os.path.exists(receipt))
                if entry["decision"] == "selected":
                    self.assertGreater(entry["skill_score"], job.BASELINE_FORECAST_SKILL)
                    self.assertIn("forecast sign-receipt", entry["sign_command"])
                    self.assertIn("--metrics-file", entry["sign_command"])
                    with open(os.path.join(self.tmp, "out", entry["commit_id"], "metrics.json")) as fh:
                        metrics = json.load(fh)
                    self.assertEqual(sorted(metrics), ["bias", "mae", "rmse", "skill_score"])
                else:
                    self.assertNotIn("sign_command", entry)

    def test_cap_limits_receipts_per_cell_and_lead(self):
        _, summary, _ = self.run_job({**ENABLED, "SKILL_DEFINITION": "rmse_sigma"}, "--dry-run", "--scorer-bin", BIN,
                                     "--cap-per-cell-lead", "1")
        decided, _ = self.decisions(summary)
        for station in fx.STATIONS:
            selected = [n for n, e in decided.items() if self.index[n][1] == station and e["decision"] == "selected"]
            self.assertLessEqual(len(selected), 1, station)

    def test_anti_gaming_zeroes_copies_under_both_definitions(self):
        for definition in job.SKILL_DEFINITIONS:
            env = {**ENABLED, "SKILL_DEFINITION": definition, "FORECAST_ANTI_GAMING": "1"}
            _, summary, printed = self.run_job(env, "--dry-run", "--scorer-bin", BIN,
                                               "--reference-forecasts", self.references)
            self.assertTrue(summary["anti_gaming"])
            self.assertIn("with anti-gaming", printed)
            decided, _ = self.decisions(summary)
            for name, entry in decided.items():
                strategy = self.index[name][0]
                if strategy in ("climatology", "persistence", "reference"):
                    self.assertEqual(entry["skill_score"], 0.0, (definition, name))
                    self.assertEqual(entry["decision"], "below_baseline")
                    with open(os.path.join(self.tmp, "reveals", name, "commit.json")) as fh:
                        cid = json.load(fh)["commit_id"]
                    self.assertFalse(os.path.exists(os.path.join(self.tmp, "out", cid, "score.json")))
            skilled = [e for n, e in decided.items() if self.index[n][0] == "skilled"]
            self.assertTrue(all(e["decision"] == "selected" for e in skilled), definition)

    def test_signing_runs_the_cli_once_per_selected_forecast(self):
        log = os.path.join(self.tmp, "cli-calls.jsonl")
        fake = os.path.join(self.tmp, "fake-wrfcoin")
        with open(fake, "w") as fh:
            fh.write(f"#!{sys.executable}\nimport json, sys\nopen({log!r}, 'a').write(json.dumps(sys.argv[1:]) + '\\n')\n")
        os.chmod(fake, os.stat(fake).st_mode | stat.S_IXUSR)
        _, summary, printed = self.run_job({**ENABLED, "SKILL_DEFINITION": "mae_clim"}, "--scorer-bin", BIN, "--cli", fake)
        selected = [f for f in summary["forecasts"] if f["decision"] == "selected"]
        with open(log) as fh:
            calls = [json.loads(line) for line in fh]
        self.assertEqual(len(calls), len(selected))
        self.assertTrue(all(c[2:4] == ["forecast", "sign-receipt"] for c in calls))
        self.assertTrue(all(f["signed"] for f in selected))
        self.assertIn(f"{len(selected)} receipt(s) signed", printed)


if __name__ == "__main__":
    unittest.main()
