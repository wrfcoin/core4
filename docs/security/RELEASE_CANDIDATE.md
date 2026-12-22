# The release candidate record

One owner-written record names the candidate. `scripts/release_candidate.py` reads it for the release workflow, `scripts/release_intake.py`
(Windows files) and, in the infra repository, `testnet/scripts/candidate_check.py` (sidecar images). A missing, placeholder, extra or
repeated field refuses.

## Source record, written before any build

| Field | Content |
|---|---|
| `schema` | `wrfcoin-release-candidate/1` |
| `core_commit`, `infra_commit` | full 40 hex. The only place a commit is written |
| `tag` | the release tag |
| `platforms` | exactly the node assets the release publishes, e.g. `linux-x86_64`, `linux-aarch64`, `windows-x86_64.exe` |
| `previous` | per sidecar (`station-registrar`, `bond-admission`): `{"first_install": true}`, or `first_install: false` with `image_digest` (`sha256:`, never a tag) and `cli_sha256` |

## Artifacts record, written after the builds

| Field | Content |
|---|---|
| `schema` | `wrfcoin-release-artifacts/1` |
| `source_sha256` | pin of the source record it belongs to |
| `windows` | `null` until the run exists; then `repository`, `head_repository`, `event`, `run_id`, `run_attempt`, `digests` for `setup`, `node`, `cli`, `attester` |
| `sidecar` | `null` until built; then per role `arch`, `cli_sha256`, `built_by` (`builder`, `run`, `features`, `build_inputs_sha256`) |

## Approving, without files approving themselves

1. The owner writes the source record, runs `release_candidate.py pin FILE`, and sets the record and its pin where the checks read them.
2. Builds run. Each producing step must print the digest of what it built in its own log.
3. The owner copies those digests **from the run log or the builder's log** into the artifacts record. Never compute them from a
   downloaded or staged file: that approves whatever was downloaded. There is no command that generates a record from files.
4. The owner pins the artifacts record the same way and sends the pin separately from the files.

In the workflow the source record is the repository variable `WRFCOIN_CANDIDATE` and its pin `WRFCOIN_CANDIDATE_SHA256`.

## Limits

- Whoever can set both variables can approve anything. Who may edit them, and whether to move them to a protected environment, is a repository setting.
- The workflow and its checks come from the tagged commit. A commit from before these checks has none: the workflow cannot refuse it.
  Check afterwards from a trusted checkout: `release_candidate.py published DIR` on the downloaded node files and their build manifests. It does not check signatures: verify them as a required second step, and give `published` a folder holding only the node release. The run id in the Windows section is recorded but compared with nothing; check it by hand.
- Pins and commit strings in binaries catch mistakes. They are not signatures and do not stop a deliberate forgery by a builder.
