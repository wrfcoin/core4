#!/usr/bin/env python3
"""Refusals of release_candidate.py, release_intake.py and release_stage_check.py: at least one per rule.

Each case changes one thing in a record or folder that is otherwise accepted, and names the refusal it
expects. The last test compares the refusal codes in the sources with the ones seen here, so a new rule
without a case fails. Stdlib only; needs no release, secret or network.

Run: python3 scripts/test_release_records.py
"""
import contextlib
import copy
import hashlib
import io
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import release_candidate as rc  # noqa: E402
import release_intake as intake  # noqa: E402
import release_stage_check as stage  # noqa: E402

SEEN = set()


def h(text):
    return hashlib.sha256(text.encode()).hexdigest()


COMMIT = h("core")[:40]
SOURCE = {
    "schema": rc.SOURCE, "core_commit": COMMIT, "infra_commit": h("infra")[:40], "tag": "v1.2.3",
    "platforms": ["linux-x86_64"],
    "previous": {"station-registrar": {"first_install": True},
                 "bond-admission": {"first_install": False, "image_digest": "sha256:" + h("image"),
                                    "cli_sha256": h("old cli")}},
}
FILES = {role: ("bytes of " + role).encode() for role in rc.WINDOWS}


def sidecar(name):
    return {"arch": "amd64", "cli_sha256": h("cli " + name),
            "built_by": {"builder": "ct102", "run": "run-1", "features": ["hsm"], "build_inputs_sha256": h("in")}}


def artifacts():
    return {"schema": rc.ARTIFACTS, "source_sha256": rc.pin_of(SOURCE),
            "windows": {"repository": rc.REPOSITORY, "head_repository": rc.REPOSITORY, "event": "push",
                        "run_id": "123", "run_attempt": "1",
                        "digests": {r: hashlib.sha256(b).hexdigest() for r, b in FILES.items()}},
            "sidecar": {name: sidecar(name) for name in rc.SIDECARS}}


def put(doc, path, value):
    """doc with the value at path ('a.b') replaced, or removed when value is DROP."""
    doc = copy.deepcopy(doc)
    *parents, last = path.split(".")
    at = doc
    for key in parents:
        at = at[key]
    if value is DROP:
        del at[last]
    else:
        at[last] = value
    return doc


DROP = object()


class Case(unittest.TestCase):
    def refused(self, code, call, *args):
        with self.subTest(code=code), self.assertRaises(rc.Refused) as caught:
            call(*args)
        self.assertEqual(str(caught.exception), code)
        SEEN.add(code)

    def folder(self, files):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        for name, data in files.items():
            (pathlib.Path(tmp.name) / name).write_bytes(data)
        return pathlib.Path(tmp.name)


class SourceRecord(Case):
    def test_the_good_record_is_accepted(self):
        self.assertEqual(rc.source(json.dumps(SOURCE), rc.pin_of(SOURCE)), SOURCE)
        # Layout does not change the pin; content does.
        self.assertEqual(rc.source(json.dumps(SOURCE, indent=3) + "\n", rc.pin_of(SOURCE)), SOURCE)

    def test_the_record_and_its_pin(self):
        good, pin = json.dumps(SOURCE), rc.pin_of(SOURCE)
        self.refused("record-unset", rc.source, "", pin)
        for bad in ("", "0" * 64, pin[:63], pin.upper()):
            self.refused("pin-unset", rc.source, good, bad)
        self.refused("pin-mismatch", rc.source, good, h("other"))
        self.refused("not-json", rc.source, "{", pin)
        self.refused("duplicate-key", rc.source, '{"tag": 1, "tag": 2}', pin)

    def test_each_field(self):
        image = "previous.bond-admission.image_digest"
        for code, path, value in (
            ("source-fields", "tag", DROP), ("source-fields", "note", "x"),
            ("source-schema", "schema", rc.ARTIFACTS),
            ("core_commit-unset", "core_commit", "a" * 40), ("core_commit-unset", "core_commit", COMMIT[:39]),
            ("infra_commit-unset", "infra_commit", "TODO"),
            ("tag-unset", "tag", "1.2.3"), ("tag-unset", "tag", "v1.2.3 "),
            ("platforms-unset", "platforms", []), ("platforms-unset", "platforms", ["amiga"]),
            ("platforms-unset", "platforms", ["linux-x86_64"] * 2),
            ("previous-roles", "previous.bond-admission", DROP),
            ("previous-unset", "previous.bond-admission", None),
            ("previous-unset", "previous.bond-admission.first_install", "no"),
            ("previous-fields", "previous.station-registrar.cli_sha256", h("x")),
            ("previous-fields", "previous.bond-admission.cli_sha256", DROP),
            ("previous-image-not-a-digest", image, "registrar:latest"),
            ("previous-image-not-a-digest", image, "sha256:" + "0" * 64),
            ("previous-cli-unset", "previous.bond-admission.cli_sha256", "0" * 64),
            ("bad-shape", "platforms", [["linux-x86_64"]]),
        ):
            doc = put(SOURCE, path, value)
            self.refused(code, rc.source, json.dumps(doc), rc.pin_of(doc))


class ArtifactsRecord(Case):
    def check(self, doc, section):
        return rc.artifacts(json.dumps(doc), rc.pin_of(doc), rc.pin_of(SOURCE), SOURCE, section)

    def test_the_good_record_is_accepted(self):
        for section in ("windows", "sidecar"):
            self.assertEqual(self.check(artifacts(), section), artifacts()[section])

    def test_each_field(self):
        digests = artifacts()["windows"]["digests"]
        role = "sidecar.bond-admission"
        for code, section, path, value in (
            ("artifacts-fields", "windows", "note", "x"),
            ("artifacts-schema", "windows", "schema", rc.SOURCE),
            ("artifacts-for-another-candidate", "windows", "source_sha256", h("another")),
            ("windows-unset", "windows", "windows", None), ("sidecar-unset", "sidecar", "sidecar", None),
            ("windows-fields", "windows", "windows.run_id", DROP),
            ("repository", "windows", "windows.repository", "fork/core4"),
            ("repository", "windows", "windows.head_repository", "fork/core4"),
            ("event", "windows", "windows.event", "pull_request"),
            ("run", "windows", "windows.run_id", "TBD"), ("run", "windows", "windows.run_attempt", ""),
            ("windows-roles", "windows", "windows.digests.cli", DROP),
            ("windows-digest-unset", "windows", "windows.digests.cli", "0" * 64),
            ("windows-digests-repeat", "windows", "windows.digests.cli", digests["node"]),
            ("sidecar-roles", "sidecar", role, DROP), ("sidecar-fields", "sidecar", role + ".arch", DROP),
            ("sidecar-digest-unset", "sidecar", role + ".cli_sha256", "todo"),
            ("sidecar-digest-unset", "sidecar", role + ".arch", "unknown"),
            ("built_by-fields", "sidecar", role + ".built_by.run", DROP),
            ("built_by-unset", "sidecar", role + ".built_by.builder", "placeholder"),
            ("built_by-unset", "sidecar", role + ".built_by.build_inputs_sha256", ""),
            ("built_by-unset", "sidecar", role + ".built_by.features", "hsm"),
            ("built_by-unset", "sidecar", role + ".built_by.features", ["hsm", ""]),
            ("previous-cli-is-the-new-cli", "sidecar", role + ".cli_sha256", h("old cli")),
        ):
            self.refused(code, self.check, put(artifacts(), path, value), section)

    def test_no_pin_for_an_incomplete_record(self):
        self.assertEqual(rc.checked_pin(json.dumps(SOURCE)), rc.pin_of(SOURCE))
        self.assertEqual(rc.checked_pin(json.dumps(artifacts())), rc.pin_of(artifacts()))
        self.refused("tag-unset", rc.checked_pin, json.dumps(put(SOURCE, "tag", "TODO")))
        empty = {**artifacts(), "windows": None, "sidecar": None}
        self.refused("nothing-to-approve", rc.checked_pin, json.dumps(empty))
        self.refused("artifacts-schema", rc.checked_pin, json.dumps(put(artifacts(), "source_sha256", "x")))
        self.refused("event", rc.checked_pin, json.dumps(put(artifacts(), "windows.event", "schedule")))


def release_files(platforms=("linux-x86_64",)):
    """A staged release as release-signing.yml leaves it."""
    out = {}
    for p in platforms:
        name = "wrfcoin-node-" + p
        out[name] = b"\x7fELF " + COMMIT.encode()
        manifest = {"SOURCE_COMMIT": COMMIT, "BUILD_TARGET": rc.TARGETS[p], "ARTIFACT_NAME": name,
                    "ARTIFACT_SHA256": hashlib.sha256(out[name]).hexdigest()}
        out[name + ".build-manifest.env"] = "".join(f"{k}={v}\n" for k, v in manifest.items()).encode()
        out[name + ".buildinfo.json"] = out[name + ".provenance.json"] = b"{}"
    out["SHA256SUMS"] = "".join(f"{hashlib.sha256(d).hexdigest()}  {n}\n" for n, d in out.items()).encode()
    for name in stage.expected(platforms):
        out.setdefault(name, b"-")
    return out


NODE = "wrfcoin-node-linux-x86_64"
MANIFEST = NODE + ".build-manifest.env"


class Published(Case):
    def test_guard(self):
        rc.guard(SOURCE, "v1.2.3", COMMIT)
        self.refused("tag-is-not-the-candidate-tag", rc.guard, SOURCE, "v1.2.4", COMMIT)
        self.refused("checkout-is-not-the-candidate-commit", rc.guard, SOURCE, "v1.2.3", h("x")[:40])

    def test_published_files(self):
        good = release_files()
        rc.published(SOURCE, self.folder(good))
        other = h("other")[:40].encode()
        without = b"\x7fELF no commit"
        for code, files in (
            ("published-platform-set", {**good, "wrfcoin-node-macos-x86_64": b"x"}),
            ("published-platform-set", {n: d for n, d in good.items() if n != MANIFEST}),
            ("published-from-another-commit", {**good, MANIFEST: good[MANIFEST].replace(COMMIT.encode(), other)}),
            ("published-file-differs", {**good, NODE: good[NODE] + b"!"}),
            ("published-binary-lacks-the-commit", {**good, NODE: without, MANIFEST: good[MANIFEST].replace(
                hashlib.sha256(good[NODE]).hexdigest().encode(), hashlib.sha256(without).hexdigest().encode())}),
        ):
            self.refused(code, rc.published, SOURCE, self.folder(files))


class Intake(Case):
    def admit(self, files, art=None, src=None):
        art, src = art or artifacts(), src or SOURCE
        folder = self.folder(files)
        return intake.admit(json.dumps(src), rc.pin_of(src), json.dumps(art), rc.pin_of(art),
                            {role: folder / role for role in files})

    def test_admits_only_the_recorded_bytes(self):
        self.assertEqual(self.admit(FILES), [])
        self.assertEqual(self.admit({**FILES, "cli": b"other"}), ["digest:cli"])
        self.assertEqual(self.admit({**FILES, "cli": FILES["node"], "node": FILES["cli"]}), ["digest:cli", "digest:node"])
        self.assertEqual(self.admit({r: b for r, b in FILES.items() if r != "setup"}), ["role-set"])
        self.assertEqual(self.admit(FILES, put(artifacts(), "windows.event", "pull_request")), ["event"])
        self.assertEqual(self.admit(FILES, src=put(SOURCE, "tag", "v9.9.9")), ["artifacts-for-another-candidate"])
        folder = self.folder(FILES)
        paths = {role: folder / role for role in FILES} | {"cli": folder / "missing"}
        good = json.dumps(SOURCE), rc.pin_of(SOURCE), json.dumps(artifacts()), rc.pin_of(artifacts())
        self.assertEqual(intake.admit(*good, paths), ["digest:cli"])

    def test_roles_on_the_command_line(self):
        args = [f"{role}=x" for role in rc.WINDOWS]
        self.assertEqual(set(intake.roles(args)), set(rc.WINDOWS))
        for bad in (args[1:], args + ["setup=y"], args[1:] + ["other=x"], args[1:] + ["setup="], args[1:] + ["setup"]):
            self.refused("role-set", intake.roles, bad)


class StageCheck(Case):
    PLATFORMS = ["linux-x86_64"]

    def seal(self, files):
        return stage.seal(self.folder(files), self.PLATFORMS, COMMIT)

    def test_seal(self):
        good = release_files()
        errors, lines = self.seal(good)
        self.assertEqual((errors, len(lines)), ([], len(good)))
        sums = good["SHA256SUMS"]
        first = sums.splitlines(keepends=True)[0]
        for expected, files in (
            ([f"missing {NODE}.asc"], {n: d for n, d in good.items() if n != NODE + ".asc"}),
            (["unlisted notes.txt"], {**good, "notes.txt": b"x"}),
            # The SBOM files are never part of what is uploaded.
            (["unlisted npm-sbom.cdx.json"], {**good, "npm-sbom.cdx.json": b"x"}),
            ([f"SHA256SUMS digest wrong for {NODE}.buildinfo.json"], {**good, NODE + ".buildinfo.json": b"x"}),
            ([f"duplicate checksum path {NODE}"], {**good, "SHA256SUMS": sums + first}),
            (["SHA256SUMS paths differ from the payload set"], {**good, "SHA256SUMS": sums.replace(first, b"")}),
        ):
            with self.subTest(expected):
                self.assertEqual(self.seal(files)[0], expected)
        for key, value in (("SOURCE_COMMIT", COMMIT), ("BUILD_TARGET", rc.TARGETS["linux-x86_64"]),
                           ("ARTIFACT_NAME", NODE + "\n"), ("ARTIFACT_SHA256", hashlib.sha256(good[NODE]).hexdigest())):
            with self.subTest(key):
                changed = good[MANIFEST].replace(f"{key}={value}".encode(), f"{key}=other\n".encode())
                self.assertIn(f"{key} wrong for {NODE}", self.seal({**good, MANIFEST: changed})[0])

    def command(self, mode, files, lines):
        folder, listing = self.folder(files), self.folder({"m": "\n".join(lines).encode()}) / "m"
        run = subprocess.run([sys.executable, HERE / "release_stage_check.py", mode, listing, folder],
                             capture_output=True, text=True)
        return run.returncode, [line.removeprefix("REFUSED: ") for line in run.stderr.splitlines()]

    def test_compare_and_published(self):
        good = release_files()
        lines = self.seal(good)[1]
        sbom = {name: b"sbom" for name in stage.SBOM}
        self.assertEqual(len(sbom), 4)
        for mode in ("compare", "published"):
            with self.subTest(mode):
                self.assertEqual(self.command(mode, good, lines), (0, []))
                self.assertEqual(self.command(mode, {**good, NODE: b"x"}, lines), (1, [f"bytes differ {NODE}"]))
                self.assertEqual(self.command(mode, {n: d for n, d in good.items() if n != NODE}, lines),
                                 (1, [f"missing {NODE}"]))
                self.assertEqual(self.command(mode, {**good, "extra.json": b"x"}, lines), (1, ["unlisted extra.json"]))
                self.assertEqual(self.command(mode, good, []), (1, ["empty manifest"]))
        # The SBOM job adds its four files to the published release, before or after this check. By exact name only.
        self.assertEqual(self.command("published", {**good, **sbom}, lines), (0, []))
        self.assertEqual(self.command("published", {**good, **sbom, "npm-sbom.cdx.json.exe": b"x"}, lines),
                         (1, ["unlisted npm-sbom.cdx.json.exe"]))
        self.assertEqual(self.command("compare", {**good, **sbom}, lines),
                         (1, [f"unlisted {name}" for name in sorted(sbom)]))
        # A sealed name is compared even if it is one of the four.
        sealed = lines + [f"{h('sealed')}  {stage.SBOM[0]}"]
        self.assertEqual(self.command("published", {**good, **sbom}, sealed), (1, [f"bytes differ {stage.SBOM[0]}"]))

    def test_the_sbom_names_are_the_ones_the_sbom_job_attaches(self):
        workflows = HERE.parent / ".github" / "workflows"
        attach = (workflows / "sbom-generate.yml").read_text().split("- name: Attach SBOMs to release")[1]
        listed = re.findall(r"^ +sbom/(\S+)$", attach.split("- name:")[0], re.M)
        self.assertEqual(sorted(listed), sorted(stage.SBOM))
        signing = (workflows / "release-signing.yml").read_text()
        self.assertIn("release_stage_check.py published staged-manifest.txt published", signing)
        self.assertIn("release_stage_check.py compare staged-manifest.txt artifacts", signing)


class CommandLines(Case):
    def run_main(self, module, argv, environ=None):
        err, out = io.StringIO(), io.StringIO()
        before = dict(os.environ)
        try:
            os.environ.update(environ or {})
            with contextlib.redirect_stderr(err), contextlib.redirect_stdout(out):
                code = module.main(argv)
        finally:
            os.environ.clear()
            os.environ.update(before)
        return code, err.getvalue().strip(), out.getvalue().strip()

    def test_anything_else_is_a_refusal(self):
        for module in (rc, intake):
            for argv in ([], ["approve"], ["pin"], ["guard", "v1.2.3"], ["admit", "x"]):
                code, err, _ = self.run_main(module, argv)
                self.assertEqual(code, 1, argv)
                self.assertTrue(err.startswith("REFUSED:"), err)
        SEEN.add("usage")
        self.assertEqual(self.run_main(rc, ["approve"])[1], "REFUSED: usage")

    def test_good_input_and_a_missing_record(self):
        folder = self.folder({"s": json.dumps(SOURCE).encode(), "a": json.dumps(artifacts()).encode(), **FILES})
        self.assertEqual(self.run_main(rc, ["pin", str(folder / "s")]), (0, "", rc.pin_of(SOURCE)))
        roles = [f"{r}={folder / r}" for r in rc.WINDOWS]
        admit = ["admit", str(folder / "s"), rc.pin_of(SOURCE), str(folder / "a"), rc.pin_of(artifacts())]
        code, _, out = self.run_main(intake, admit + roles)
        self.assertEqual((code, out), (0, f"ADMITTED 4 files for commit {COMMIT}"))
        self.assertEqual(self.run_main(intake, admit + roles[1:])[:2], (1, "REFUSED: role-set"))
        (folder / "cli").write_bytes(b"changed")
        self.assertEqual(self.run_main(intake, admit + roles)[:2], (1, "REFUSED: digest:cli"))
        unset = {"WRFCOIN_CANDIDATE": "", "WRFCOIN_CANDIDATE_SHA256": ""}
        self.assertEqual(self.run_main(rc, ["guard", "v1.2.3", COMMIT], unset)[:2], (1, "REFUSED: record-unset"))
        record = {"WRFCOIN_CANDIDATE": json.dumps(SOURCE), "WRFCOIN_CANDIDATE_SHA256": rc.pin_of(SOURCE)}
        self.assertEqual(self.run_main(rc, ["guard", "v1.2.3", COMMIT], record)[0], 0)


class ZEveryRuleHasACase(unittest.TestCase):
    """Runs last (unittest sorts classes by the order below)."""

    def test_every_refusal_code_was_seen(self):
        text = "".join((HERE / f).read_text() for f in ("release_candidate.py", "release_intake.py"))
        # The code is the string that ends a need(...) or fields(...) call, which spans two lines at most.
        lines = text.splitlines()
        codes = {m.group(1) for n, line in enumerate(lines) if (m := re.search(r'"([a-z_]+(?:-[a-z]+)*)"\)$', line))
                 and re.search(r"\b(need|fields)\(", lines[n - 1] + line)}
        codes |= set(re.findall(r'Refused\("([a-z-]+)"\)', text))
        codes |= {"windows-unset", "sidecar-unset"}  # section + "-unset"
        self.assertGreater(len(codes), 35, sorted(codes))
        self.assertEqual(codes - SEEN, set())


def load_tests(loader, _tests, _pattern):
    return unittest.TestSuite(loader.loadTestsFromTestCase(c) for c in (
        SourceRecord, ArtifactsRecord, Published, Intake, StageCheck, CommandLines, ZEveryRuleHasACase))


if __name__ == "__main__":
    unittest.main()
