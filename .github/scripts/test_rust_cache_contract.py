from pathlib import Path
import subprocess
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[2]


class CacheContractTests(unittest.TestCase):
    def test_dependency_setup_preserves_toolchains(self):
        source = (ROOT / "scripts/dev_setup.sh").read_text()
        function = source.split("function install_rustup_components_and_nightly {", 1)[
            1
        ].split("function install_cargo_sort", 1)[0]
        result = subprocess.run(
            [
                "bash",
                "-c",
                "rustup(){ printf '%s\\n' \"$*\"; }; "
                "APTOS_PRESERVE_TOOLCHAINS=true; f(){" + function + "\nf",
            ],
            text=True,
            capture_output=True,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), "show active-toolchain")

    def test_real_cache_service_uses_two_fresh_jobs_and_same_identity(self):
        workflow = yaml.safe_load(
            (ROOT / ".github/workflows/validate-rust-cache.yaml").read_text()
        )
        self.assertEqual(workflow["jobs"]["warm"]["needs"], "cold")
        caches = []
        for job in ("cold", "warm"):
            caches.append(
                next(
                    s for s in workflow["jobs"][job]["steps"] if s.get("id") == "cache"
                )
            )
        self.assertEqual(
            caches[0]["with"]["shared-key"], caches[1]["with"]["shared-key"]
        )
        self.assertEqual(caches[0]["with"]["env-vars"], "APTOS_BUILD_ENV")
        self.assertEqual(caches[1]["with"]["save-if"], "false")

    def test_dependency_setup_keeps_caller_selected_llvm(self):
        action = yaml.safe_load(
            (ROOT / ".github/actions/rust-setup/action.yaml").read_text()
        )
        step = next(
            s
            for s in action["runs"]["steps"]
            if s.get("name") == "Linux - install protoc and related tools"
        )
        self.assertEqual(
            step["env"]["APTOS_COMPILERS_READY"], "${{ inputs.COMPILERS_READY }}"
        )
        prebuilt = yaml.safe_load(
            (ROOT / ".github/actions/rust-prebuilt-setup/action.yaml").read_text()
        )
        fallback = next(
            s
            for s in prebuilt["runs"]["steps"]
            if s.get("uses") == "./.github/actions/rust-setup"
        )
        self.assertEqual(fallback["with"]["COMPILERS_READY"], "true")
        source = (ROOT / "scripts/dev_setup.sh").read_text()
        start = '  install_build_essentials "$PACKAGE_MANAGER"'
        block = start + source.split(start, 1)[1].split("  install_openssl_dev", 1)[0]
        stubs = "install_build_essentials(){ :; }; install_pkg(){ :; }; install_clang_lld(){ echo llvm; }; "
        for value, expected in [
            ("unset APTOS_COMPILERS_READY", "llvm"),
            ("APTOS_COMPILERS_READY=true", ""),
        ]:
            with self.subTest(value=value):
                result = subprocess.run(
                    ["bash", "-ec", f"{stubs}{value}; PACKAGE_MANAGER=apt\n{block}"],
                    text=True,
                    capture_output=True,
                    check=True,
                )
                self.assertEqual(result.stdout.strip(), expected)


if __name__ == "__main__":
    unittest.main()
