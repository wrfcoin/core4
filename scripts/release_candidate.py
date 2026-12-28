"""The owner's record of one release candidate. Every packaging check reads it; none writes it. Stdlib only.

  release_candidate.py pin FILE                    print the SHA-256 the owner sends by a separate route
  release_candidate.py guard TAG HEAD_COMMIT       build job: this checkout and tag are the recorded ones
  release_candidate.py published DIR               owner: published node files and manifests match the record

Two records, so that nothing built can approve itself:
  source    written before any build: commits, tag, platforms, previous sidecar pairs
  artifacts written after the builds: digests copied from each producing run's own log, bound to the
            source record by its pin
Both are pinned. This tool has no command that creates either from files.

guard and published read WRFCOIN_CANDIDATE (the record text) and WRFCOIN_CANDIDATE_SHA256.
"""
import hashlib
import json
import os
import pathlib
import re
import sys

SOURCE = "wrfcoin-release-candidate/1"
ARTIFACTS = "wrfcoin-release-artifacts/1"
TARGETS = {
    "linux-x86_64": "x86_64-unknown-linux-gnu",
    "linux-aarch64": "aarch64-unknown-linux-gnu",
    "windows-x86_64.exe": "x86_64-pc-windows-msvc",
    "macos-x86_64": "x86_64-apple-darwin",
    "macos-aarch64": "aarch64-apple-darwin",
}
SIDECARS = ("station-registrar", "bond-admission")
WINDOWS = ("setup", "node", "cli", "attester")
REPOSITORY = "wrfcoin/core4"
EVENTS = ("push", "workflow_dispatch")


class Refused(Exception):
    pass


def need(ok, code):
    if not ok:
        raise Refused(code)


def commit(v):
    # One repeated character is a filled-in placeholder, not a commit.
    return isinstance(v, str) and bool(re.fullmatch(r"[0-9a-f]{40}", v)) and len(set(v)) > 1


def release_tag(v):
    return isinstance(v, str) and bool(re.fullmatch(r"v\d+(\.\d+)*(-[0-9A-Za-z.]+)?", v))


def sha256(v):
    return isinstance(v, str) and bool(re.fullmatch(r"(?!0{64})[0-9a-f]{64}", v))


def image(v):
    return isinstance(v, str) and v.startswith("sha256:") and sha256(v[7:])


def text(v):
    return isinstance(v, str) and bool(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:/#-]*", v)) \
        and v.lower() not in ("todo", "tbd", "unset", "unknown", "placeholder", "none", "null")


def fields(obj, names, code):
    """Exactly these keys: an unlisted one refuses, so a misspelled field cannot be silently ignored."""
    need(isinstance(obj, dict) and set(obj) == set(names), code)


def _pairs(pairs):
    out = dict(pairs)
    need(len(out) == len(pairs), "duplicate-key")
    return out


def parse(raw):
    try:
        return json.loads(raw, object_pairs_hook=_pairs)
    except (ValueError, RecursionError):
        raise Refused("not-json")


def pin_of(doc):
    """Over the parsed content, so a trailing newline or re-indent in a settings field changes nothing."""
    return hashlib.sha256(json.dumps(doc, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def _pinned(raw, pin):
    need(raw, "record-unset")
    need(sha256(pin), "pin-unset")
    doc = parse(raw)
    need(pin_of(doc) == pin, "pin-mismatch")
    return doc


def _shaped(check):
    """A record of the wrong shape refuses like any other, without a traceback."""
    def run(*args):
        try:
            return check(*args)
        except (TypeError, KeyError, AttributeError, ValueError, RecursionError):
            raise Refused("bad-shape")
    return run


@_shaped
def source(raw, pin):
    r = _pinned(raw, pin)
    fields(r, ("schema", "core_commit", "infra_commit", "tag", "platforms", "previous"), "source-fields")
    need(r["schema"] == SOURCE, "source-schema")
    need(commit(r["core_commit"]), "core_commit-unset")
    need(commit(r["infra_commit"]), "infra_commit-unset")
    need(release_tag(r["tag"]), "tag-unset")
    p = r["platforms"]
    need(isinstance(p, list) and p and len(set(p)) == len(p) and set(p) <= set(TARGETS), "platforms-unset")
    fields(r["previous"], SIDECARS, "previous-roles")
    for role in SIDECARS:
        prev = r["previous"][role]
        need(isinstance(prev, dict) and isinstance(prev.get("first_install"), bool), "previous-unset")
        if prev["first_install"]:
            fields(prev, ("first_install",), "previous-fields")
        else:
            fields(prev, ("first_install", "image_digest", "cli_sha256"), "previous-fields")
            need(image(prev["image_digest"]), "previous-image-not-a-digest")
            need(sha256(prev["cli_sha256"]), "previous-cli-unset")
    return r


@_shaped
def artifacts(raw, pin, src_pin, src, section):
    """section: 'windows' or 'sidecar'. A section not yet filled is null, and refuses only its reader."""
    a = _pinned(raw, pin)
    fields(a, ("schema", "source_sha256", "windows", "sidecar"), "artifacts-fields")
    need(a["schema"] == ARTIFACTS, "artifacts-schema")
    need(a["source_sha256"] == src_pin, "artifacts-for-another-candidate")
    body = a[section]
    need(body is not None, section + "-unset")
    if section == "windows":
        fields(body, ("repository", "head_repository", "event", "run_id", "run_attempt", "digests"), "windows-fields")
        need(body["repository"] == REPOSITORY and body["head_repository"] == REPOSITORY, "repository")
        need(body["event"] in EVENTS, "event")
        need(text(body["run_id"]) and text(body["run_attempt"]), "run")
        fields(body["digests"], WINDOWS, "windows-roles")
        need(all(sha256(v) for v in body["digests"].values()), "windows-digest-unset")
        need(len(set(body["digests"].values())) == len(WINDOWS), "windows-digests-repeat")
    else:
        fields(body, SIDECARS, "sidecar-roles")
        for role in SIDECARS:
            s = body[role]
            fields(s, ("arch", "cli_sha256", "built_by"), "sidecar-fields")
            need(text(s["arch"]) and sha256(s["cli_sha256"]), "sidecar-digest-unset")
            b = s["built_by"]
            fields(b, ("builder", "run", "features", "build_inputs_sha256"), "built_by-fields")
            need(text(b["builder"]) and text(b["run"]) and sha256(b["build_inputs_sha256"]), "built_by-unset")
            need(isinstance(b["features"], list) and all(text(f) for f in b["features"]), "built_by-unset")
            prev = src["previous"][role]
            need(prev["first_install"] or prev["cli_sha256"] != s["cli_sha256"], "previous-cli-is-the-new-cli")
    return body


def source_from_env(environ=os.environ):
    return source(environ.get("WRFCOIN_CANDIDATE", ""), environ.get("WRFCOIN_CANDIDATE_SHA256", ""))


@_shaped
def checked_pin(raw):
    """The pin of a record that is complete enough to approve; a placeholder gets none."""
    doc = parse(raw)
    pin = pin_of(doc)
    if doc.get("schema") == SOURCE:
        source(raw, pin)
    else:
        need(doc.get("schema") == ARTIFACTS and sha256(doc.get("source_sha256")), "artifacts-schema")
        need(doc.get("windows") is not None or doc.get("sidecar") is not None, "nothing-to-approve")
        for section in ("windows", "sidecar"):
            if doc[section] is not None:
                # The previous-pair rule needs the source record; admit and the sidecar gate apply it.
                artifacts(raw, pin, doc["source_sha256"],
                          {"previous": {r: {"first_install": True} for r in SIDECARS}}, section)
    return pin


def guard(record, tag, head):
    need(tag == record["tag"], "tag-is-not-the-candidate-tag")
    need(head == record["core_commit"], "checkout-is-not-the-candidate-commit")


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def described(folder, platform, commit):
    """The build manifest must describe the file beside it, the platform in its name and the candidate."""
    name = "wrfcoin-node-" + platform
    binary, manifest = folder / name, folder / (name + ".build-manifest.env")
    if not (binary.is_file() and manifest.is_file()):
        return []
    said = dict(line.split("=", 1) for line in manifest.read_text().splitlines() if "=" in line)
    want = {"ARTIFACT_NAME": name, "ARTIFACT_SHA256": digest(binary),
            "BUILD_TARGET": TARGETS[platform], "SOURCE_COMMIT": commit}
    return [f"{key} wrong for {name}" for key, value in want.items() if said.get(key) != value]

def published(record, folder):
    folder = pathlib.Path(folder)
    nodes = {"wrfcoin-node-" + p for p in record["platforms"]}
    manifests = {n + ".build-manifest.env" for n in nodes}
    # Everything that looks like a node file or its manifest, so an extra platform cannot ride along.
    sidecar_files = re.compile(r"\.(buildinfo|provenance)\.json$|\.(asc|sha256|sha512)$")
    found = {p.name for p in folder.glob("wrfcoin-node-*") if not sidecar_files.search(p.name)}
    need(found == nodes | manifests, "published-platform-set")
    for platform in record["platforms"]:
        name = "wrfcoin-node-" + platform
        lines = (folder / (name + ".build-manifest.env")).read_text().splitlines()
        need([l for l in lines if l.startswith("SOURCE_COMMIT=")] == ["SOURCE_COMMIT=" + record["core_commit"]],
             "published-from-another-commit")
        need(not described(folder, platform, record["core_commit"]), "published-file-differs")
        need(record["core_commit"].encode() in (folder / name).read_bytes(), "published-binary-lacks-the-commit")


def main(argv):
    try:
        if argv[0] == "pin" and len(argv) == 2:
            print(checked_pin(pathlib.Path(argv[1]).read_text()))
        elif argv[0] == "guard" and len(argv) == 3:
            guard(source_from_env(), argv[1], argv[2])
        elif argv[0] == "published" and len(argv) == 2:
            published(source_from_env(), argv[1])
        else:
            raise Refused("usage")
    except (Refused, OSError, IndexError) as e:
        print("REFUSED:", e, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
