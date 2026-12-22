"""Exact-set check for release assets: seal before upload, compare after download. Stdlib only.

  stage_check.py seal STAGED_DIR                          prints "<sha256>  <name>" for every asset; platforms and
                                                          commit come from the pinned candidate record
  stage_check.py compare MANIFEST DOWNLOADED_DIR          exactly the sealed files
  stage_check.py published MANIFEST DOWNLOADED_DIR        the same, plus the SBOM files by name
"""
import hashlib, pathlib, sys

import release_candidate as rc

PER_BINARY = ("", ".build-manifest.env", ".buildinfo.json", ".provenance.json")
CHECKSUMMED = ("", ".build-manifest.env")

# sbom-generate.yml attaches these to the same release, in its own time, so they may or may not be there yet.
# Their bytes are not sealed here; nothing else may stand beside the sealed files.
SBOM = ("npm-sbom.cdx.json", "rust-sbom.cdx.json", "combined-sbom-metadata.json", "vulnerability-summary.md")

def expected(platforms):
    signed, plain = ["CHECKSUMS.txt", "SHA256SUMS"], []
    for p in platforms:
        name = "wrfcoin-node-" + p
        signed += [name + s for s in PER_BINARY]
        plain += [name + s + a for s in CHECKSUMMED for a in (".sha256", ".sha512")]
    return set(signed) | {n + ".asc" for n in signed} | set(plain)

digest, described = rc.digest, rc.described

def seal(folder, platforms, commit):
    """Errors, and the manifest lines. Platforms and commit come from the record, never from the files."""
    folder, errors = pathlib.Path(folder), []
    want = expected(platforms)
    have = {p.name for p in folder.iterdir()}
    errors += [f"missing {n}" for n in sorted(want - have)] + [f"unlisted {n}" for n in sorted(have - want)]
    listed = []
    sums = folder / "SHA256SUMS"
    if sums.is_file():
        for line in sums.read_text().splitlines():
            sha, _, name = line.partition("  ")
            listed.append(name)
            if not (folder / name).is_file() or digest(folder / name) != sha:
                errors.append(f"SHA256SUMS digest wrong for {name}")
    errors += [f"duplicate checksum path {n}" for n in sorted({n for n in listed if listed.count(n) > 1})]
    payloads = {"wrfcoin-node-" + p + s for p in platforms for s in PER_BINARY}
    if set(listed) != payloads:
        errors.append("SHA256SUMS paths differ from the payload set")
    for platform in platforms:
        errors += described(folder, platform, commit)
    return errors, [f"{digest(folder / n)}  {n}" for n in sorted(want & have)]

def compare(manifest_lines, folder, beside=()):
    """beside: names that may stand next to the sealed files. A sealed name is always compared."""
    want = dict(reversed(line.split("  ", 1)) for line in manifest_lines)
    have = {p.name: digest(p) for p in pathlib.Path(folder).iterdir() if p.name in want or p.name not in beside}
    if not want:
        return ["empty manifest"]
    return ([f"missing {n}" for n in sorted(set(want) - set(have))]
            + [f"unlisted {n}" for n in sorted(set(have) - set(want))]
            + [f"bytes differ {n}" for n in sorted(set(want) & set(have)) if want[n] != have[n]])

if __name__ == "__main__":
    if sys.argv[1] == "seal":
        try:
            record = rc.source_from_env()
            errors, lines = seal(sys.argv[2], record["platforms"], record["core_commit"])
        except rc.Refused as e:
            errors, lines = [str(e)], []
        print("\n".join(lines))
    else:
        errors = compare(pathlib.Path(sys.argv[2]).read_text().splitlines(), sys.argv[3],
                         SBOM if sys.argv[1] == "published" else ())
    for e in errors:
        print("REFUSED:", e, file=sys.stderr)
    sys.exit(bool(errors))
