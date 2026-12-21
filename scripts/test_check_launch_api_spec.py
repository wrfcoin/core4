#!/usr/bin/env python3

import tempfile
import unittest
from pathlib import Path

import yaml

from check_launch_api_spec import check
from launch_api_routes import parse_routes

ROOT = Path(__file__).resolve().parents[1]
SPEC = ROOT / "docs/api/launch-api.openapi.yaml"
ROUTES = ROOT / "native-chain/src/bin/launch_api/routes/mod.rs"


class LaunchApiSpecCheckTest(unittest.TestCase):
    def _write_spec(self, document: dict) -> Path:
        temp = tempfile.NamedTemporaryFile(mode="w", suffix=".yaml", delete=False)
        yaml.safe_dump(document, temp, sort_keys=False)
        temp.close()
        self.addCleanup(Path(temp.name).unlink)
        return Path(temp.name)

    def test_current_tree_is_green(self):
        self.assertEqual(check(SPEC, ROUTES), [])

    def test_invented_path_is_red(self):
        document = yaml.safe_load(SPEC.read_text())
        document["paths"]["/invented"] = {
            "get": {"responses": {"200": {"description": "invented"}}}
        }
        errors = check(self._write_spec(document), ROUTES)
        self.assertIn("phantom spec operation: GET /invented", errors)

    def test_removed_core_route_is_red(self):
        document = yaml.safe_load(SPEC.read_text())
        del document["paths"]["/health"]
        errors = check(self._write_spec(document), ROUTES)
        self.assertIn("missing core operation: GET /health", errors)

    def test_unregistered_head_options_trace_are_red(self):
        for method in ("head", "options", "trace"):
            with self.subTest(method=method):
                document = yaml.safe_load(SPEC.read_text())
                document["paths"]["/health"][method] = {
                    "responses": {"200": {"description": "phantom"}}
                }
                errors = check(self._write_spec(document), ROUTES)
                self.assertIn(f"phantom spec operation: {method.upper()} /health", errors)

    def test_privacy_routes_are_labelled_feature_gated(self):
        privacy = [r for r in parse_routes(ROUTES) if r["path"].startswith("/privacy/")]
        self.assertGreaterEqual(len(privacy), 13)
        custody = {
            "/privacy/keys/register",
            "/privacy/stealth-keys/generate",
            "/privacy/stealth-address/create",
            "/privacy/ring-signature/create",
            "/privacy/payload/decrypt",
        }
        for r in privacy:
            expected = "privacy+privacy-server-keys" if r["path"] in custody else "privacy"
            self.assertEqual(r["feature"], expected, r["path"])
        ungated = [r for r in parse_routes(ROUTES) if r["path"] == "/health"]
        self.assertEqual([r["feature"] for r in ungated], [None])

    def test_cfg_label_comes_from_the_guard_not_the_path(self):
        source = (
            'let scope = scope.route("/open/{id}", web::get().to(a));\n'
            '#[cfg(feature = "demo")]\n'
            'let scope = { scope.route("/plain", web::post().to(b)) };\n'
            'let scope = scope.route("/after", web::get().to(c));\n'
        )
        with tempfile.NamedTemporaryFile("w", suffix=".rs", delete=False) as handle:
            handle.write(source)
        self.addCleanup(Path(handle.name).unlink)
        labels = {r["path"]: r["feature"] for r in parse_routes(handle.name)}
        self.assertEqual(labels, {"/open/{id}": None, "/plain": "demo", "/after": None})

    def test_gated_route_in_spec_without_marker_is_red(self):
        document = yaml.safe_load(SPEC.read_text())
        document["paths"]["/privacy/commitment/create"] = {
            "post": {"responses": {"200": {"description": "gated"}}}
        }
        path = self._write_spec(document)
        errors = check(path, ROUTES)
        self.assertIn(
            "feature-gated operation not marked x-feature: privacy: POST /privacy/commitment/create",
            errors,
        )
        document["paths"]["/privacy/commitment/create"]["post"]["x-feature"] = "privacy"
        self.assertEqual(check(self._write_spec(document), ROUTES), [])

    @staticmethod
    def _validate_stake_status_contract(document: dict) -> list[str]:
        errors: list[str] = []
        op = document.get("paths", {}).get("/transactions/stake/{address}", {}).get("get", {})
        ref = (
            op.get("responses", {})
            .get("200", {})
            .get("content", {})
            .get("application/json", {})
            .get("schema", {})
            .get("$ref")
        )
        if ref != "#/components/schemas/StakeStatus":
            errors.append("stake status GET response must reference #/components/schemas/StakeStatus")
        schema = document.get("components", {}).get("schemas", {}).get("StakeStatus", {})
        required = set(schema.get("required", []))
        props = schema.get("properties", {})
        for opt_field in ("account_initialized", "maturity_measured"):
            if opt_field in required:
                errors.append(f"{opt_field} must remain optional")
            prop = props.get(opt_field)
            if not isinstance(prop, dict):
                errors.append(f"missing optional property: {opt_field}")
            elif prop.get("type") != "boolean":
                errors.append(f"{opt_field} must have type boolean")
            elif not prop.get("description"):
                errors.append(f"{opt_field} must document its meaning")
        for decimal_field in (
            "stake_required",
            "stake_locked",
            "spendable_balance",
            "earned_balance_total",
        ):
            if props.get(decimal_field, {}).get("type") != "string":
                errors.append(f"{decimal_field} must remain type string")
        if props.get("contribution_rewards", {}).get("type") != "object":
            errors.append("contribution_rewards must remain type object")
        if props.get("maturity_percent", {}).get("type") != "number":
            errors.append("maturity_percent must remain type number")
        return errors

    def test_stake_status_schema_keeps_optional_evidence_booleans_and_string_decimals(self):
        document = yaml.safe_load(SPEC.read_text(encoding="utf-8"))
        self.assertEqual(self._validate_stake_status_contract(document), [])

        # Older responses missing both optional booleans still satisfy required fields.
        legacy_required = set(document["components"]["schemas"]["StakeStatus"]["required"])
        legacy_sample = {
            "address": "0x0000000000000000000000000000000000000001",
            "stake_required": "0",
            "stake_locked": "0",
            "spendable_balance": "0",
            "earned_balance_total": "0",
            "contribution_rewards": {},
            "maturity_percent": 100.0,
            "note": "legacy",
        }
        self.assertTrue(legacy_required.issubset(legacy_sample.keys()))
        self.assertNotIn("account_initialized", legacy_required)
        self.assertNotIn("maturity_measured", legacy_required)

    def test_stake_status_schema_mutations_are_red(self):
        base = yaml.safe_load(SPEC.read_text(encoding="utf-8"))
        for field in ("account_initialized", "maturity_measured"):
            with self.subTest(removed=field):
                mut = yaml.safe_load(yaml.safe_dump(base))
                del mut["components"]["schemas"]["StakeStatus"]["properties"][field]
                self.assertIn(
                    f"missing optional property: {field}",
                    self._validate_stake_status_contract(mut),
                )
            with self.subTest(wrong_type=field):
                mut = yaml.safe_load(yaml.safe_dump(base))
                mut["components"]["schemas"]["StakeStatus"]["properties"][field]["type"] = "string"
                self.assertIn(
                    f"{field} must have type boolean",
                    self._validate_stake_status_contract(mut),
                )
            with self.subTest(made_required=field):
                mut = yaml.safe_load(yaml.safe_dump(base))
                mut["components"]["schemas"]["StakeStatus"]["required"].append(field)
                self.assertIn(
                    f"{field} must remain optional",
                    self._validate_stake_status_contract(mut),
                )


if __name__ == "__main__":
    unittest.main()
