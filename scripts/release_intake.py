"""Admit Windows release inputs only against the owner's two pinned records. File names are ignored.

  release_intake.py admit SOURCE SOURCE_PIN ARTIFACTS ARTIFACTS_PIN setup=FILE node=FILE cli=FILE attester=FILE
  release_intake.py digests setup=FILE node=FILE cli=FILE attester=FILE    (the build job prints these in its log)

Exit 0 only after "ADMITTED" (or four digest lines). Anything else, including no arguments, refuses.

The commit, run and digests are never taken from the files. There is no commit argument: the source record is
the only place it is written.
"""
import hashlib
import pathlib
import sys

import release_candidate as rc


def admit(source_raw, source_pin, artifacts_raw, artifacts_pin, files):
    """files: {role: path}. Returns refusals; empty means these bytes belong to the recorded candidate."""
    try:
        src = rc.source(source_raw, source_pin)
        win = rc.artifacts(artifacts_raw, artifacts_pin, source_pin, src, "windows")
    except rc.Refused as e:
        return [str(e)]
    out = [] if set(files) == set(rc.WINDOWS) else ["role-set"]
    for role in set(rc.WINDOWS) & set(files):
        path = pathlib.Path(files[role])
        if not path.is_file() or hashlib.sha256(path.read_bytes()).hexdigest() != win["digests"][role]:
            out.append("digest:" + role)
    return sorted(out)


def roles(args):
    """Exactly one existing file for each of the four roles."""
    out = {}
    for arg in args:
        role, sep, path = arg.partition("=")
        rc.need(sep and path and role in rc.WINDOWS and role not in out, "role-set")
        out[role] = pathlib.Path(path)
    rc.need(set(out) == set(rc.WINDOWS), "role-set")
    return out


def main(argv):
    try:
        if argv[:1] == ["admit"] and len(argv) >= 5:
            source_raw = pathlib.Path(argv[1]).read_text()
            refusals = admit(source_raw, argv[2], pathlib.Path(argv[3]).read_text(), argv[4], roles(argv[5:]))
            if refusals:
                for code in refusals:
                    print("REFUSED:", code, file=sys.stderr)
                return 1
            print("ADMITTED", len(rc.WINDOWS), "files for commit", rc.source(source_raw, argv[2])["core_commit"])
        elif argv[:1] == ["digests"]:
            files = roles(argv[1:])
            lines = ["%s %s" % (r, hashlib.sha256(files[r].read_bytes()).hexdigest()) for r in rc.WINDOWS]
            print("\n".join(lines))
        else:
            raise rc.Refused("usage")
    except (rc.Refused, OSError, UnicodeError) as e:
        print("REFUSED:", e, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
