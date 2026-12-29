"""Offline release role and measured-command regression tests."""

import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))

import check_release_features as gate
from write_build_info import build_info

ROOT = Path(__file__).resolve().parents[1]
SIGNED = "full-mining,p2p,hsm,upgrade-notice-fetch,local-proposal-reservation,pin-rejection-fence,share-block-slots"
CLIENT = "full-mining,p2p,hsm"
FORBIDDEN = ("dev-endpoints", "panic-drill", "privacy-server-keys", "zk")
TARGET = "x86_64-unknown-linux-gnu"
COMMIT = "a" * 40


class Profiles(unittest.TestCase):
    def test_signed_node(self):
        text = (ROOT / ".github/workflows/release-signing.yml").read_text()
        definition = [line.strip() for line in text.splitlines() if line.strip().startswith("RELEASE_NODE_FEATURES:")]
        self.assertEqual(definition, [f"RELEASE_NODE_FEATURES: '{SIGNED}'"])
        gate.check_signing(text)
        for name in ("build-binaries", "build-binaries-macos"):
            job = text.split(f"\n  {name}:\n", 1)[1].split("\n  #", 1)[0]
            self.assertEqual(job.count("scripts/check_release_features.py"), 1)
            self.assertIn('export WRFCOIN_BUILD_COMMIT="$(git rev-parse HEAD)"', job)
            self.assertIn("SOURCE_COMMIT=$(git rev-parse HEAD)", job)
            if name == "build-binaries":
                self.assertIn('env_prefix="$env_prefix WRFCOIN_BUILD_COMMIT=$WRFCOIN_BUILD_COMMIT"', job)
            else:
                self.assertIn("RUSTFLAGS=%q WRFCOIN_BUILD_COMMIT=%s %s", job)
            self.assertLess(job.index("scripts/write_build_info.py"), job.index("scripts/check_release_features.py"))
            self.assertLess(job.index("scripts/check_release_features.py"), job.index("actions/upload-artifact"))
            for flag in ("--manifest", "--command-file", "--build-info", "--target"):
                self.assertIn(flag, job.split("scripts/check_release_features.py", 1)[1])

    def test_fixture_workflow_runs_on_both_events(self):
        text = (ROOT / ".github/workflows/release-gate-fixtures.yml").read_text()
        self.assertIn("run: python3 -m unittest scripts/test_release_features.py -v", text)
        self.assertIn("run: python3 -m unittest scripts.test_verify_release_digest_signer -v", text)
        self.assertIn("run: python3 -m unittest scripts.test_release_signing_integration -v", text)
        self.assertIn("run: python3 scripts/test_release_records.py", text)
        self.assertIn("run: python3 scripts/test_release_gates.py", text)
        for event in ("pull_request", "push"):
            paths = text.split(f"\n  {event}:\n", 1)[1].split("paths:\n", 1)[1]
            entries = []
            for line in paths.splitlines():
                if not line.startswith("      - "):
                    break
                entries.append(line.strip()[2:].strip("'"))
            for path in ("scripts/test_release_records.py", "scripts/release_candidate.py",
                         "scripts/release_intake.py", "scripts/release_stage_check.py",
                         ".github/workflows/sbom-generate.yml", "scripts/check_release_features.py", "scripts/test_release_features.py",
                         "scripts/verify_release_digest_signer.py", "scripts/test_verify_release_digest_signer.py",
                         "scripts/test_release_signing_integration.py",
                         "scripts/write_build_info.py", ".github/workflows/release-signing.yml",
                         ".github/workflows/windows-node-build.yml", ".github/workflows/release-gate-fixtures.yml"):
                self.assertIn(path, entries)

    def test_arm_openssl_isolation(self):
        text = (ROOT / ".github/workflows/release-signing.yml").read_text()
        self.assertIn("      - name: Stage ARM64 OpenSSL", text)
        step = text.split("      - name: Stage ARM64 OpenSSL", 1)[1].split("\n      - name:", 1)[0]
        self.assertIn("if: matrix.cross", step)
        for setting in ("arch=arm64", "signed-by=/usr/share/keyrings/ubuntu-archive-keyring.gpg",
                        "https://ports.ubuntu.com/ubuntu-ports", "jammy-security", "jammy-updates",
                        "APT::Architecture=arm64", "Dir::Etc::sourceparts=-", "Dir::Etc::sourcelist=",
                        "Dir::State::lists=", "Dir::State::status=", "Dir::Cache=",
                        "download libssl-dev:arm64 libssl3:arm64", "dpkg-deb -x",
                        "usr/include/aarch64-linux-gnu/openssl", "usr/lib/aarch64-linux-gnu",
                        "aarch64-linux-gnu-gcc", "-lssl -lcrypto"):
            self.assertIn(setting, step)
        for unsafe in ("sudo", "--add-architecture", "trusted=yes", "--allow-unauthenticated", "/etc/apt/"):
            self.assertNotIn(unsafe, step)
        build = text.split("      - name: Build release binary", 1)[1].split("\n      - name:", 1)[0]
        self.assertNotIn("export OPENSSL_", build)
        for name in ("INCLUDE_DIR", "LIB_DIR"):
            self.assertIn(f"export AARCH64_UNKNOWN_LINUX_GNU_OPENSSL_{name}=", build)
        # Syntax only: never invoke the installation or build commands.
        for block in (step, build):
            script = textwrap.dedent(block.split("run: |\n", 1)[1])
            subprocess.run(["bash", "-n"], input=script, text=True, check=True)

    def test_arm_staging_with_offline_tools(self):
        text = (ROOT / ".github/workflows/release-signing.yml").read_text()
        step = text.split("      - name: Stage ARM64 OpenSSL", 1)[1].split("\n      - name:", 1)[0]
        script = textwrap.dedent(step.split("run: |\n", 1)[1])
        # Only mkdir/cp and fixture tools are on PATH. No package manager,
        # external repositories, compiler, privilege escalation or Rust.
        tools = {
            "apt-get": """
                if [[ "$*" == *"download libssl-dev:arm64 libssl3:arm64" ]]; then
                    : > libssl-dev_1_arm64.deb
                    : > libssl3_1_arm64.deb
                else
                    [[ "$*" == *" update" ]]
                fi
            """,
            "dpkg-deb": """
                if [[ "$1" == -f && "$3" == Package ]]; then
                    echo "${2%%_*}"
                elif [[ "$1" == -f ]]; then
                    echo "$ARCH"
                elif [[ "$1" == -x && "$3" == "$PWD" ]]; then
                    mkdir -p usr/include/{aarch64-linux-gnu/,}openssl usr/lib/aarch64-linux-gnu
                    echo fixture > usr/include/aarch64-linux-gnu/openssl/opensslconf.h
                    echo fixture > usr/lib/aarch64-linux-gnu/libssl.so
                    if [[ "$CRYPTO" == yes ]]; then echo fixture > usr/lib/aarch64-linux-gnu/libcrypto.so; fi
                else
                    exit 1
                fi
            """,
            "aarch64-linux-gnu-gcc": """
                read -r include
                [[ "$include" == '#include <openssl/ssl.h>' ]]
                [[ -s usr/include/openssl/opensslconf.h ]]
                [[ "$*" == *"-I$PWD/usr/include -L$PWD/usr/lib/aarch64-linux-gnu "* ]]
                echo probe > tls-probe
            """,
        }
        for arch, crypto, succeeds in [("arm64", "yes", True), ("amd64", "yes", False), ("arm64", "no", False)]:
            with self.subTest(arch=arch, crypto=crypto), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                for name in ("mkdir", "cp"):
                    (root / name).symlink_to(shutil.which(name))
                for name, body in tools.items():
                    tool = root / name
                    tool.write_text("#!/bin/bash\nset -eu\n" + textwrap.dedent(body))
                    tool.chmod(0o700)
                result = subprocess.run(
                    ["/bin/bash", "-c", script], cwd=root, capture_output=True, text=True,
                    env={"PATH": tmp, "RUNNER_TEMP": tmp, "ARCH": arch, "CRYPTO": crypto},
                )
                self.assertEqual(result.returncode == 0, succeeds, result.stderr)
                self.assertEqual((root / "arm64-openssl/tls-probe").is_file(), succeeds)

    def test_windows_client(self):
        text = (ROOT / ".github/workflows/windows-node-build.yml").read_text()
        gate.check_client(text)
        for extra in (*FORBIDDEN, "upgrade-notice-fetch"):
            with self.subTest(extra=extra), self.assertRaises(ValueError):
                gate.check_client(text.replace(CLIENT, CLIENT + "," + extra))

    def test_signed_override_or_extra_feature(self):
        text = (ROOT / ".github/workflows/release-signing.yml").read_text()
        for changed in [
            text + "\n  RELEASE_NODE_FEATURES: 'full-mining,p2p'\n",
            text.replace('"${RELEASE_NODE_FEATURES}"', '"full-mining,p2p"', 1),
            text.replace("CARGO_FEATURES=${RELEASE_NODE_FEATURES}", "CARGO_FEATURES=p2p", 1),
            text.replace(",local-proposal-reservation,pin-rejection-fence", ""),
            text.replace(",pin-rejection-fence", ""),
            text.replace(",share-block-slots", ""),
            text.replace("Verify release feature manifests before signing", "Skip manifest check"),
            text.replace("scripts/verify_release_digest_signer.py", "true"),
            text.replace("--expected-fingerprint", "--ignored-fingerprint"),
            text.replace("--require-provenance", ""),
            text.replace('--expected-features "${RELEASE_NODE_FEATURES}"', ""),
            text.replace('if [[ "$feature_lines" -ne 1 ]]; then', 'if false; then'),
            text.replace('read -r -a fprs <<< "$RELEASE_SIGNING_FINGERPRINTS"', '# removed'),
            text.replace('gpg --batch --export "${fprs[@]}"', 'gpg --batch --export $RELEASE_SIGNING_FINGERPRINTS'),
            *(text.replace(SIGNED, SIGNED + "," + f) for f in FORBIDDEN),
        ]:
            with self.assertRaises(ValueError):
                gate.check_signing(changed)

    def test_container_only_checks_node_not_attester(self):
        text = ("RUN cargo build --release --locked -p wrfcoin-native-chain "
                "--bin launch_api --features \"" + SIGNED + "\"\n"
                "RUN cargo build --release --bin oracle_attester --features hsm,attester")
        gate.check_container(text)
        with self.assertRaises(ValueError):
            gate.check_container(text.replace(SIGNED, CLIENT))


class Evidence(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        env = patch.dict(os.environ, RUNNER_TEMP=str(root))
        env.start()
        self.addCleanup(env.stop)
        self.info = root / "node.buildinfo.json"
        self.command = root / "build-command.txt"
        self.manifest = root / "node.build-manifest.env"
        self.write()

    def write(self, features=SIGNED, target=TARGET):
        # Bash printf %q escapes both the RUSTFLAGS space and the feature commas.
        prefix = "RUSTFLAGS=-C\\ target-cpu=generic "
        if target == "aarch64-unknown-linux-gnu":
            prefix += "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc "
            root = Path(os.environ["RUNNER_TEMP"]) / "arm64-openssl/usr"
            prefix += shlex.join([
                f"AARCH64_UNKNOWN_LINUX_GNU_OPENSSL_INCLUDE_DIR={root}/include",
                f"AARCH64_UNKNOWN_LINUX_GNU_OPENSSL_LIB_DIR={root}/lib/aarch64-linux-gnu",
            ]) + " "
        prefix += f"WRFCOIN_BUILD_COMMIT={COMMIT} "
        cmd = (prefix + "cargo build --release --locked --bin launch_api --target "
               + target + " --features " + features.replace(",", "\\,") + "\n")
        self.command.write_text(cmd)
        self.info.write_text(json.dumps(build_info(cmd, "rustc 1.98.0\nrelease: 1.98.0", "1.98.0")))
        self.manifest.write_text(
            f"SOURCE_COMMIT={COMMIT}\nBUILD_TARGET={target}\nCARGO_PACKAGE=wrfcoin-native-chain\n"
            f"CARGO_BIN=launch_api\nCARGO_FEATURES={features}\n"
        )

    def verify(self, target=TARGET):
        gate.check_evidence(self.manifest, self.command, self.info, target)

    def test_matrix(self):
        for target in (TARGET, "aarch64-unknown-linux-gnu", "x86_64-pc-windows-msvc",
                       "x86_64-apple-darwin", "aarch64-apple-darwin"):
            with self.subTest(target=target):
                self.write(target=target)
                self.verify(target)

    def test_source_commit_is_required_and_bound_to_the_command(self):
        assignment = f"WRFCOIN_BUILD_COMMIT={COMMIT} "
        original = self.command.read_text()
        without = original.replace(assignment, "")
        for command in (without, assignment + without, assignment + original,
                        original.replace(COMMIT, "b" * 40)):
            with self.subTest(command=command), self.assertRaises(ValueError):
                self.command.write_text(command)
                self.info.write_text(json.dumps(build_info(command, "rustc 1.98.0\nrelease: 1.98.0", "1.98.0")))
                self.verify()
        self.write()
        self.manifest.write_text(self.manifest.read_text().replace(f"SOURCE_COMMIT={COMMIT}\n", ""))
        with self.assertRaises(ValueError):
            self.verify()

    def test_matching_invalid_commits_are_not_release_revisions(self):
        for bad in ("", "0" * 40, "a" * 8, "g" * 40):
            with self.subTest(commit=bad), self.assertRaises(ValueError):
                self.write()
                for file in (self.command, self.info, self.manifest):
                    file.write_text(file.read_text().replace(COMMIT, bad))
                self.verify()

    def test_consistent_but_wrong_features(self):
        for features in ["full-mining,p2p", CLIENT, SIGNED.replace(",hsm", ""),
                         SIGNED.replace("p2p,hsm", "hsm,p2p"), SIGNED + ",hsm",
                         *(SIGNED + "," + f for f in FORBIDDEN)]:
            with self.subTest(features=features), self.assertRaises(ValueError):
                self.write(features)
                self.verify()

    def test_independent_drift(self):
        for file in (self.command, self.info, self.manifest):
            with self.subTest(file=file.name), self.assertRaises(ValueError):
                self.write()
                file.write_text(file.read_text().replace("hsm", "dev-endpoints"))
                self.verify()

    def test_extra_flag_and_wrong_binary(self):
        for suffix in [" --all-features", " -F zk", " --features dev-endpoints", " --bin other"]:
            with self.subTest(suffix=suffix), self.assertRaises(ValueError):
                self.write()
                cmd = self.command.read_text().strip() + suffix
                self.command.write_text(cmd)
                self.info.write_text(json.dumps({"buildCommand": cmd}))
                self.verify()

    def test_cli_checks_measurements_and_rejects_partial_input(self):
        argv = [sys.executable, str(ROOT / "scripts/check_release_features.py"),
                "--target", TARGET, "--manifest", str(self.manifest),
                "--command-file", str(self.command), "--build-info", str(self.info)]
        for command, status in [(argv, 0), (argv[:-2], 2)]:
            result = subprocess.run(command, capture_output=True, text=True)
            self.assertEqual(result.returncode, status, result.stderr)
        self.write(CLIENT)
        result = subprocess.run(argv, capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn("CARGO_FEATURES", result.stderr)

    def test_arm_cannot_fall_back_to_host_openssl(self):
        for bad in ("/usr/lib/x86_64-linux-gnu", "/usr/lib", ""):
            self.write(target=gate.ARM)
            correct = str(Path(os.environ["RUNNER_TEMP"]) / "arm64-openssl/usr/lib/aarch64-linux-gnu")
            command = self.command.read_text().replace(correct, bad)
            self.command.write_text(command)
            self.info.write_text(json.dumps({"buildCommand": command.strip()}))
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                self.verify(gate.ARM)

    def test_wrong_target(self):
        with self.assertRaises(ValueError):
            self.verify("x86_64-apple-darwin")

    def test_duplicate_keys_and_missing_fields(self):
        for file, value in [
            (self.manifest, self.manifest.read_text() + f"CARGO_FEATURES={SIGNED}\n"),
            (self.info, '{"buildCommand":"ignored",' + self.info.read_text()[1:]),
            (self.info, "{}"), (self.command, ""), (self.manifest, "CARGO_FEATURES=p2p\n"),
        ]:
            with self.subTest(file=file.name), self.assertRaises(ValueError):
                self.write()
                file.write_text(value)
                self.verify()


if __name__ == "__main__":
    unittest.main()
