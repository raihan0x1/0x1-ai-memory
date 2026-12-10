#!/usr/bin/env python3
"""Unit tests for scripts/sonar-guard.py static checks."""

from __future__ import annotations

import importlib.util
import pathlib
import tempfile
import unittest

GUARD_PATH = pathlib.Path(__file__).resolve().with_name("sonar-guard.py")
SPEC = importlib.util.spec_from_file_location("sonar_guard", GUARD_PATH)
assert SPEC and SPEC.loader
guard = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(guard)


class SonarGuardTests(unittest.TestCase):
    def test_rust_permissions_flags_loose_modes_only(self) -> None:
        src = '\n'.join(
            [
                '// Permissions::from_mode(0o777)',
                'let msg = "from_mode(0o755)";',
                'let bad = Permissions::from_mode(0o755);',
                'let bad_group = Permissions::from_mode(0o770);',
                'let ok_dir = Permissions::from_mode(0o700);',
                'let ok_file = Permissions::from_mode(0o600);',
            ]
        )
        clean = guard.strip_rust_comments_and_strings(src)
        errs = guard.check_rust_permissions(pathlib.Path("sample.rs"), clean)
        self.assertEqual(len(errs), 2, errs)
        self.assertIn("0o755", errs[0])
        self.assertIn("0o770", errs[1])

    def test_async_blocking_flags_direct_std_fs_and_allows_spawn_blocking(self) -> None:
        src = """
        async fn bad_handler() {
            let _ = std::fs::read_to_string("/tmp/x");
        }
        async fn ok_handler() {
            let _ = tokio::fs::read_to_string("/tmp/x").await;
            let _ = tokio::task::spawn_blocking(|| std::fs::read_to_string("/tmp/y")).await;
        }
        """
        clean = guard.strip_rust_comments_and_strings(src)
        errs = guard.check_rust_async_blocking(pathlib.Path("async.rs"), clean)
        self.assertEqual(len(errs), 1, errs)
        self.assertIn("std::fs::read_to_string", errs[0])

    def test_check_workflows_scans_yml_yaml_permissions_sha_and_locked(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            wf_dir = pathlib.Path(tmp)
            (wf_dir / "bad.yaml").write_text(
                "on: push\njobs:\n  b:\n    steps:\n      - uses: some/action@v1\n      - run: cargo build --release\n",
                encoding="utf-8",
            )
            (wf_dir / "good.yml").write_text(
                "on: push\npermissions:\n  contents: read\njobs:\n  g:\n    steps:\n      - uses: actions/checkout@v4\n      - uses: dtolnay/rust-toolchain@39008827e6b4319a349e9a42dfc90579dd25f1ca\n      - run: cargo build --release --locked\n",
                encoding="utf-8",
            )
            errs = guard.check_workflows(wf_dir)
            joined = "\n".join(errs)
            self.assertEqual(len(errs), 3, errs)
            self.assertIn("bad.yaml", joined)
            self.assertIn("permissions:", joined)
            self.assertIn("40-char commit SHA", joined)
            self.assertIn("--locked", joined)

    def test_check_installer_requires_https_tlsv12(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            bad = pathlib.Path(tmp) / "install-bad.sh"
            bad.write_text("curl -fsSL https://example.com/x\n", encoding="utf-8")
            errs = guard.check_installer(bad)
            self.assertEqual(len(errs), 1, errs)

            good = pathlib.Path(tmp) / "install-good.sh"
            good.write_text(
                "curl -fsSL --proto '=https' --tlsv1.2 https://example.com/x\n",
                encoding="utf-8",
            )
            self.assertEqual(guard.check_installer(good), [])

    def test_check_leaked_secrets_flags_real_tokens_tailscale_and_private_patterns(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            priv = root / "private.patterns"
            priv.write_text("# comment\ninternal\\.corp\\.example\n", encoding="utf-8")

            bad = root / "bad.md"
            secret_tok = "sk-or-v1-" + "aabbccddeeff00112233445566778899"
            tailscale_ip = "100." + "118.164.6"
            bad.write_text(
                f"key={secret_tok}\n"
                f"ip={tailscale_ip}\n"
                "host=https://internal.corp.example/api\n",
                encoding="utf-8",
            )
            errs = guard.check_leaked_secrets([bad], priv)
            self.assertEqual(len(errs), 3, errs)

            ok = root / "ok.rs"
            ok.write_text(
                'let sample = "sk-or-v1-1234567890abcdef1234567890abcdef";\n'
                'let fixture = "Bearer abcdefghijklmnopqrstuvwxyz123456"; // sonar-guard: allow-fixture\n',
                encoding="utf-8",
            )
            self.assertEqual(guard.check_leaked_secrets([ok], priv), [])

    def test_check_launcher_and_api_enforces_fixed_bins_and_same_origin(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "npm/bin").mkdir(parents=True)
            (root / "ui/src/pages").mkdir(parents=True)

            (root / "npm/bin/0x1-memory.mjs").write_text(
                "spawnSync('tar', ['-xzf', x]);\n", encoding="utf-8"
            )
            (root / "ui/src/api.ts").write_text(
                "export async function req(p) { return fetch(p); }\n", encoding="utf-8"
            )
            (root / "ui/src/pages/BadPage.tsx").write_text(
                "export function x() { return fetch('/api/summary'); }\n", encoding="utf-8"
            )

            errs = guard.check_launcher_and_api(root)
            self.assertEqual(len(errs), 4, errs)

    def test_rust_cognitive_complexity_enforces_cap_ignores_tests_and_ratchets_legacy(self) -> None:
        src = """
        fn simple_ok(x: i32, flag: bool) -> i32 {
            if flag {
                match x {
                    n if n > 0 && n < 10 => n,
                    _ => 0,
                }
            } else if x < 0 {
                -1
            } else {
                1
            }
        }

        fn too_complex(items: &[i32]) -> i32 {
            let mut sum = 0;
            for x in items {
                if *x > 0 {
                    for y in 0..*x {
                        if y % 2 == 0 {
                            if sum > 10 || (y > 3 && sum < 20) {
                                sum += y;
                            }
                        } else {
                            sum -= 1;
                        }
                    }
                }
            }
            sum
        }

        #[cfg(test)]
        mod tests {
            fn complex_test_helper(items: &[i32]) -> i32 {
                let mut sum = 0;
                for x in items {
                    if *x > 0 {
                        for y in 0..*x {
                            if y % 2 == 0 && (sum > 10 || y > 3) {
                                sum += y;
                            }
                        }
                    }
                }
                sum
            }
        }
        """
        clean = guard.strip_rust_comments_and_strings(src)
        self.assertEqual(
            guard.check_rust_cognitive_complexity(pathlib.Path("tests/sample.rs"), clean),
            [],
        )

        errs = guard.check_rust_cognitive_complexity(
            pathlib.Path("src/sample.rs"), clean, legacy_caps={}
        )
        self.assertEqual(len(errs), 1, errs)
        self.assertIn("[rust:S3776]", errs[0])
        self.assertIn("`too_complex`", errs[0])

        # Ratchet allows at exact cap and rejects +1 regression
        self.assertEqual(
            guard.check_rust_cognitive_complexity(
                pathlib.Path("src/sample.rs"),
                clean,
                legacy_caps={("src/sample.rs", "too_complex"): 18},
            ),
            [],
        )
        ratchet_fail = guard.check_rust_cognitive_complexity(
            pathlib.Path("src/sample.rs"),
            clean,
            legacy_caps={("src/sample.rs", "too_complex"): 17},
        )
        self.assertEqual(len(ratchet_fail), 1, ratchet_fail)


if __name__ == "__main__":
    unittest.main()
