#!/usr/bin/env python3

import json
import tempfile
import unittest
from pathlib import Path

import yaml

from check_launch_api_spec import (
    check,
    check_responses,
    check_transfer_request,
    check_uncovered,
    empty_keys,
)
from launch_api_routes import handler_role, parse_routes

ROOT = Path(__file__).resolve().parents[1]
SPEC = ROOT / "docs/api/launch-api.openapi.yaml"
ROUTES = ROOT / "native-chain/src/bin/launch_api/routes/mod.rs"
UNCOVERED = ROOT / "docs/api/launch-api.uncovered.txt"
RESPONSES = ROOT / "contract-fixtures/launch-api-responses.json"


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
        document["paths"]["/privacy/commitment/create"]["post"].update(
            {"x-feature": "privacy", "x-checked": True, "x-role": "contributor", "security": [{"bearerAuth": []}]}
        )
        self.assertEqual(check(self._write_spec(document), ROUTES), [])

    def _write_responses(self, change) -> Path:
        captured = json.loads(RESPONSES.read_text())
        change({item["name"]: item for item in captured["responses"]}, captured["responses"])
        temp = tempfile.NamedTemporaryFile("w", suffix=".json", delete=False)
        json.dump(captured, temp)
        temp.close()
        self.addCleanup(Path(temp.name).unlink)
        return Path(temp.name)

    def test_captured_node_answers_match_the_spec(self):
        self.assertEqual(check_responses(SPEC, RESPONSES), [])

    def test_an_operation_without_a_mark_is_red(self):
        document = yaml.safe_load(SPEC.read_text())
        del document["paths"]["/version"]["get"]["x-checked"]
        self.assertIn("operation without x-kit or x-checked: GET /version", check(self._write_spec(document), ROUTES))

    def test_an_unquoted_comma_in_a_description_is_red(self):
        self.assertEqual(empty_keys(yaml.safe_load(SPEC.read_text())), [])
        self.assertEqual(
            empty_keys(yaml.safe_load("a: [{type: string, description: one, two}]")),
            ["$.a[0].two: no value; quote a text that contains a comma"],
        )

    def test_a_changed_node_answer_is_red(self):
        def edit(name, apply):
            return lambda by_name, _: apply(by_name[name]["body"])

        cases = {
            "account.data.nonce: required by the spec, not sent": edit("account", lambda b: b["data"].pop("nonce")),
            "account.data.extra: sent by the node, missing from the spec": edit(
                "account", lambda b: b["data"].update(extra=1)
            ),
            "account.data.nonce: the node sends int, the spec says string": edit(
                "account", lambda b: b["data"].update(nonce=7)
            ),
            "blocks.data.blocks[0].height: null, but not nullable in the spec": edit(
                "blocks", lambda b: b["data"]["blocks"][0].update(height=None)
            ),
            "account.data.balance: '1.5' does not match ^[0-9]+$": edit(
                "account", lambda b: b["data"].update(balance="1.5")
            ),
            "transaction pending.data.status: 'lost' is not one of ['pending', 'included', 'unknown']": edit(
                "transaction pending", lambda b: b["data"].update(status="lost")
            ),
            "transfer: no schema for status 201": lambda by_name, _: by_name["transfer"].update(status=201),
            "checked operation without a captured success: getBlock": lambda by_name, items: items.remove(
                by_name["block"]
            ),
            "checked operation without a captured success: version": lambda by_name, items: items.remove(
                by_name["version"]
            ),
            "readiness for the operator.checks.storage: the node sends str, the spec says object": edit(
                "readiness for the operator", lambda b: b["checks"].update(storage="ok")
            ),
            "node bonds.bonds[0].principal_base_units: the node sends int, the spec says string": edit(
                "node bonds", lambda b: b["bonds"][0].update(principal_base_units=25)
            ),
            "account: method or role differs from the spec": lambda by_name, _: by_name["account"].update(role="public"),
        }
        for expected, change in cases.items():
            with self.subTest(expected=expected):
                self.assertIn(expected, check_responses(SPEC, self._write_responses(change)))

    def test_role_and_security_follow_the_handler(self):
        document = yaml.safe_load(SPEC.read_text())
        operation = document["paths"]["/addresses/{address}"]["get"]
        operation["x-role"] = "public"
        self.assertIn(
            "x-role is public, the handler enforces reader: GET /addresses/{address}",
            check(self._write_spec(document), ROUTES),
        )
        operation["x-role"] = "reader"
        del operation["security"]
        self.assertIn(
            "security disagrees with role reader: GET /addresses/{address}",
            check(self._write_spec(document), ROUTES),
        )

    def test_role_reader_follows_a_helper_and_admits_what_it_cannot_read(self):
        self.assertEqual(handler_role(ROUTES, "mining::mine_block"), "operator")
        self.assertEqual(handler_role(ROUTES, "zk_handlers::list_circuits"), "reader")
        self.assertEqual(handler_role(ROUTES, "chain::get_chain_blocks"), "public")
        self.assertEqual(handler_role(ROUTES, "chain::no_such_handler"), "unread")
        self.assertEqual(handler_role(ROUTES, "crate::websocket::ws_index"), "unread")

    def test_every_route_is_in_the_spec_or_the_ledger(self):
        self.assertEqual(check_uncovered(SPEC, ROUTES, UNCOVERED), [])
        lines = UNCOVERED.read_text().splitlines()
        with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False) as handle:
            handle.write("\n".join([*(line for line in lines if "/blocks/mine" not in line), "GET /gone public"]))
        self.addCleanup(Path(handle.name).unlink)
        name = Path(handle.name).name
        self.assertEqual(
            check_uncovered(SPEC, ROUTES, handle.name),
            [
                f"route neither in the spec nor in {name}: POST /blocks/mine operator",
                f"stale line in {name}: GET /gone public",
            ],
        )

    def test_resource_mounted_routes_are_seen(self):
        routes = {(r["method"], r["path"]): r["handler"] for r in parse_routes(ROUTES)}
        self.assertEqual(routes[("POST", "/accounts/security-key/actions")], "security_key::submit_security_key_action")
        self.assertEqual(routes[("GET", "/node/bonds/{id}")], "node_bonds::inspect")

    def test_transfer_request_fields_follow_the_handler(self):
        handler = ROUTES.parent / "transactions.rs"
        self.assertEqual(check_transfer_request(SPEC, handler), [])
        document = yaml.safe_load(SPEC.read_text())
        del document["components"]["schemas"]["LegacyTransactionSubmitRequest"]["properties"]["fee"]
        self.assertEqual(
            check_transfer_request(self._write_spec(document), handler),
            ["transfer request field in only one of the node and the spec: fee"],
        )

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
        if props.get("contribution_rewards") != {"$ref": "#/components/schemas/ContributionRewards"}:
            errors.append("contribution_rewards must reference ContributionRewards")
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
