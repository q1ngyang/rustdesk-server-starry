"""Regression coverage for paths in the offline S6 handoff."""
from pathlib import Path
import tempfile
import unittest

from amd64_paths import compiler_flags


class OfflineBuildTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        base = Path(temp.name).resolve()
        self.vendor = base / "deps with spaces"
        self.source = base / "standalone"
        self.target = self.source / "target"
        self.compiler = base / "sdk"
        self.packages = []
        for root, source in [(self.source, None), (self.vendor / "crate-v1", "registry+local")]:
            root.mkdir(parents=True)
            manifest = root / "Cargo.toml"
            manifest.touch()
            self.packages.append(dict(source=source, manifest_path=str(manifest)))

    def flags(self):
        return compiler_flags(self.packages, self.vendor, self.source, self.target, self.compiler)

    def test_encoded_labels_and_nested_precedence(self):
        opts = self.flags().split("\x1f")
        self.assertEqual(len(opts), 4)
        self.assertIn(f"--remap-path-prefix={self.vendor}=/cargo/vendor", opts)
        self.assertIn(f"--remap-path-prefix={self.compiler}=/cargo/sysroot", opts)
        self.assertEqual(opts[-1], f"--remap-path-prefix={self.target}=/cargo/target")

    def test_vendor_parent_not_an_exact_root(self):
        self.vendor = self.vendor.parent
        with self.assertRaises(ValueError):
            self.flags()

    def test_external_manifest_by_symlink(self):
        path = Path(self.packages[1]["manifest_path"])
        path.unlink()
        path.symlink_to(self.source / "Cargo.toml")
        with self.assertRaises(ValueError):
            self.flags()

    def test_unmapped_checkout(self):
        self.packages[0]["manifest_path"] = self.packages[1]["manifest_path"]
        with self.assertRaises(ValueError):
            self.flags()

    def test_no_external_dependencies(self):
        del self.packages[1]
        with self.assertRaises(ValueError):
            self.flags()

    def test_ambiguous_prefixes(self):
        for invalid in (self.source, self.compiler / "a=b", self.compiler / "a\x1fb"):
            self.target = invalid
            with self.assertRaises(ValueError):
                self.flags()


if __name__ == "__main__":
    unittest.main()
