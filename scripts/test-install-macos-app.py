#!/usr/bin/env python3
"""Only replace a stopped OpenRoom bundle and restore it if installation fails."""
import importlib.util
from pathlib import Path
import plistlib
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("installer", Path(__file__).with_name("install-macos-app.py"))
installer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(installer)

BINARY = Path("Contents/MacOS/OpenRoom")
PLIST = Path("Contents/Info.plist")


def make_bundle(app, value, identifier="local.openroom.desktop"):
    binary = app / BINARY
    binary.parent.mkdir(parents=True)
    binary.write_text(value)
    binary.chmod(0o755)
    (app / PLIST).write_bytes(plistlib.dumps({
        "CFBundleIdentifier": identifier, "CFBundleExecutable": "OpenRoom", "CFBundlePackageType": "APPL",
    }))


class InstallTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.processes = self.enterContext(patch.object(installer.subprocess, "check_output", return_value=""))
        self.source = self.root / "dist/staging/OpenRoom.app"
        self.destination = self.root / "dist/OpenRoom-fast-engine.app"
        make_bundle(self.source, "new")
        make_bundle(self.destination, "old")

    def assert_rejected(self, destination):
        with self.assertRaises(RuntimeError):
            installer.install_app(self.source, destination)
        self.assertEqual((self.source / BINARY).read_text(), "new")

    def test_first_install_and_legacy_upgrade(self):
        new = self.root / "OpenRoom.app"
        installer.install_app(self.source, new)
        self.assertEqual((new / BINARY).read_text(), "new")
        legacy = self.root / "Legacy.app"
        make_bundle(legacy, "old", "local.advanced-explorer.desktop")
        installer.install_app(new, legacy)
        self.assertEqual((legacy / BINARY).read_text(), "new")

    def test_unrelated_directories_and_other_apps_are_untouched(self):
        other = self.root / "Other.app"
        make_bundle(other, "other", "local.openroom.desktop.fast")
        for path in (self.root / "Applications", self.root / "Photos.app", other):
            with self.subTest(path=path):
                path.mkdir(exist_ok=True)
                sentinel = path / "catalog.db"
                sentinel.write_text("keep")
                self.assert_rejected(path)
                self.assertEqual(sentinel.read_text(), "keep")

    def test_symlinks_cannot_redirect_replacement(self):
        alias = self.root / "Alias"
        alias.symlink_to(self.destination.parent)
        self.assert_rejected(alias / self.destination.name)
        for path in (self.source, self.destination, self.destination / "Contents", self.destination / PLIST,
                     self.destination / BINARY.parent, self.destination / BINARY):
            with self.subTest(path=path):
                saved = self.root / "Saved.app"
                path.rename(saved)
                path.symlink_to(saved)
                self.assert_rejected(self.destination)
                self.assertTrue(path.is_symlink())
                self.assertEqual((self.destination / BINARY).read_text(), "old")
                path.unlink()
                saved.rename(path)

    def test_invalid_first_install_and_stale_backup(self):
        previous = self.source.parent / "previous.app"
        for path in (self.root / "Applications", previous, self.source, self.source / "nested.app"):
            with self.subTest(path=path):
                self.assert_rejected(path)
        dangling = self.root / "Missing.app"
        dangling.symlink_to(self.root / "Missing")
        self.assert_rejected(dangling)
        self.assertTrue(dangling.is_symlink())
        previous.symlink_to(self.root / "Missing")
        self.assert_rejected(self.destination)
        self.assertTrue(previous.is_symlink())
        previous.unlink()
        make_bundle(previous, "recover")
        self.assert_rejected(self.destination)
        self.assertEqual((previous / BINARY).read_text(), "recover")

    def test_destination_cannot_contain_staging(self):
        self.source = self.source.rename(self.destination / "staged.app")
        self.assert_rejected(self.destination)
        self.assertEqual((self.destination / BINARY).read_text(), "old")

    def test_malformed_metadata_or_missing_binary_blocks_replacement(self):
        plist = self.destination / PLIST
        original = plist.read_bytes()
        plist.write_bytes(b"invalid")
        self.assert_rejected(self.destination)
        plist.write_bytes(original)
        (self.destination / BINARY).unlink()
        self.assert_rejected(self.destination)
        self.assertEqual(plist.read_bytes(), original)

    def test_running_app_or_worker_blocks_replacement(self):
        for suffix in ["", " --rtengine-resident"]:
            self.processes.return_value = str(self.destination / BINARY) + suffix
            with self.subTest(suffix=suffix):
                with self.assertRaisesRegex(RuntimeError, "Close"):
                    installer.install_app(self.source, self.destination)
            self.assertEqual((self.destination / BINARY).read_text(), "old")
            self.assertTrue(self.source.exists())

    def test_completed_bundle_replaces_old_bundle(self):
        self.processes.return_value = "/Applications/Other.app/Contents/MacOS/Other"
        installer.install_app(self.source, self.destination)
        self.assertEqual((self.destination / BINARY).read_text(), "new")
        self.assertFalse(self.source.exists())
        self.assertFalse((self.source.parent / "previous.app").exists())

    def test_failed_move_restores_previous_bundle(self):
        rename = Path.rename

        def fail_new_bundle(path, target):
            if path == self.source:
                raise OSError("simulated installation failure")
            return rename(path, target)

        with patch.object(Path, "rename", fail_new_bundle):
            with self.assertRaises(OSError):
                installer.install_app(self.source, self.destination)
        self.assertEqual((self.destination / BINARY).read_text(), "old")
        self.assertTrue(self.source.exists())

    def test_directory_substituted_before_rename_is_restored(self):
        rename = Path.rename
        sentinel = self.destination / "catalog.db"

        def substitute(path, target):
            if path == self.destination:
                rename(path, self.root / "Moved.app")
                path.mkdir()
                sentinel.write_text("keep")
            return rename(path, target)

        with patch.object(Path, "rename", substitute):
            self.assert_rejected(self.destination)
        self.assertEqual(sentinel.read_text(), "keep")

    def test_process_inspection_failure_leaves_old_bundle(self):
        self.processes.side_effect = OSError("unavailable")
        with self.assertRaises(OSError):
            installer.install_app(self.source, self.destination)
        self.assertEqual((self.destination / BINARY).read_text(), "old")


if __name__ == "__main__":
    unittest.main()
