#!/usr/bin/env python3
"""Check shared build locking and fail-closed Windows DLL dependency discovery."""
from importlib import import_module
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

build = import_module("build-rtengine")


class BuildTests(unittest.TestCase):
    def test_lens_index_keeps_generations_and_rejects_new_alias_collisions(self):
        from lensfun_data import name_index, profiles
        files = profiles()
        entries = name_index(files).decode().splitlines()
        self.assertEqual(entries, sorted(set(entries)))
        self.assertIn('af-szoom-nikkor24-85mmf/3.5-4.5gif-edvr\tnikon\tNikon\t'
                      'Nikon AF-S Nikkor 24-85 mm f/3.5-4.5G ED VR', entries)
        for generation in ('', ' II'):
            key = ('ef24-105mmf/4lis' + generation.strip().lower() + 'usm')
            self.assertIn(f'{key}\t\tCanon\tCanon EF 24-105mm f/4L IS{generation} USM', entries)
        files['new.xml'] = b'<lensdatabase><lens><maker>Other</maker><model>E 60mm F2.8</model><mount>Sony E</mount></lens></lensdatabase>'
        with self.assertRaisesRegex(ValueError, 'ambiguous Lensfun alias'):
            name_index(files)

    def test_lock_serializes_processes_and_releases_after_exception(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "lock"
            code = ("import sys; from importlib import import_module; from pathlib import Path; "
                    "m=import_module('build-rtengine'); "
                    "lock=m.build_lock(Path(sys.argv[1])); lock.__enter__(); print('locked', flush=True)")
            try:
                with build.build_lock(path):
                    with subprocess.Popen([sys.executable, "-c", code, str(path)],
                                          cwd=Path(__file__).parent, stdout=subprocess.PIPE) as child:
                        with self.assertRaises(subprocess.TimeoutExpired):
                            child.wait(timeout=.3)
                        child.terminate()
                        child.wait(timeout=10)
                    raise ValueError("release")
            except ValueError:
                pass
            self.assertEqual(subprocess.check_output([sys.executable, "-c", code, str(path)],
                             cwd=Path(__file__).parent, timeout=10).strip(), b"locked")

    def test_extended_patch_upgrades_partial_cache_and_rejects_conflicts(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            source = root / "metadata"
            original = "".join(f"line {i}\n" for i in range(20))
            partial = original.replace("line 2\n", "first fix\n")
            complete = partial.replace("line 16\n", "second fix\n")
            source.write_text(original)
            other = root / "preview"
            other.write_text("old\n")
            subprocess.run(["git", "-C", str(root), "add", "metadata", "preview"], check=True)
            source.write_text(complete)
            other.write_text("new\n")
            patch = root / "upgrade.patch"
            patch.write_bytes(subprocess.check_output(["git", "-C", str(root), "diff"]))
            for baseline, previous in [(original, "old\n"), (partial, "new\n"), (complete, "old\n"), (complete, "new\n")]:
                source.write_text(baseline)
                other.write_text(previous)
                build.apply_patch(root, patch)
                self.assertEqual(source.read_text(), complete)
                self.assertEqual(other.read_text(), "new\n")
            conflict = original.replace("line 16\n", "local edit\n")
            source.write_text(conflict)
            with self.assertRaises(subprocess.CalledProcessError):
                build.apply_patch(root, patch)
            self.assertEqual(source.read_text(), conflict)

    def test_added_hunks_upgrade_a_build_with_overlapping_patches(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            git = ["git", "-C", str(root)]
            subprocess.run([*git, "init", "-q"], check=True)
            # Match build_engine's checkout for the Git processes started by apply_engine_patches.
            subprocess.run([*git, "config", "core.autocrlf", "false"], check=True)
            source = root / "preview"
            original = "".join(f"line {i}\n" for i in range(20))
            source.write_bytes(original.encode())
            lens = root / "lens"
            lens.write_bytes(original.encode())
            subprocess.run([*git, "add", "preview", "lens"], check=True)
            subprocess.run([*git, "-c", "user.email=test@example.org", "-c", "user.name=test",
                            "commit", "--no-gpg-sign", "-qm", "base"], check=True)
            first, second = root / "first.patch", root / "second.patch"
            intermediate = original.replace("line 2\n", "early fix\n")
            source.write_bytes(intermediate.encode())
            # The insertion repeats the surrounding context, so Git can reapply it
            # after the second patch changes the inserted function (lens-batch/rgb).
            batch = original.replace("line 5\n", "batch\nline 2\nline 3\nline 4\nline 5\n")
            lens.write_bytes(batch.encode())
            first.write_bytes(subprocess.check_output([*git, "diff"]))
            subprocess.run([*git, "add", "preview", "lens"], check=True)
            final_lens = batch.replace("batch", "rgb").encode()
            lens.write_bytes(final_lens)
            previous = intermediate.replace("line 3\n", "later fix\n")
            latest = previous.replace("line 17\n", "new fix\n")
            source.write_bytes(latest.encode())
            second.write_bytes(subprocess.check_output([*git, "diff"]))
            for data in (previous, latest, original):
                source.write_bytes(data.encode())
                build.apply_engine_patches(root, [first, second])
                self.assertEqual(source.read_bytes(), latest.encode())
                self.assertEqual(lens.read_bytes(), final_lens)
            # A later edit to the already-replaced insertion must not bring
            # back the first patch's copy of the same function.
            subprocess.run([*git, "add", "lens"], check=True)
            updated_lens = final_lens.replace(b"rgb", b"cached rgb")
            lens.write_bytes(updated_lens)
            third = root / "third.patch"
            third.write_bytes(subprocess.check_output([*git, "diff", "--", "lens"]))
            lens.write_bytes(final_lens)
            source.write_bytes(original.encode())
            for _ in range(2):
                build.apply_engine_patches(root, [first, second, third])
                self.assertEqual(lens.read_bytes(), updated_lens)
                self.assertEqual(source.read_bytes(), latest.encode())
            lens.write_bytes(final_lens)
            conflict = latest.replace("early fix", "local edit")
            source.write_bytes(conflict.encode())
            with self.assertRaisesRegex(RuntimeError, "outside the recorded patches"):
                build.apply_engine_patches(root, [first, second])
            self.assertEqual(source.read_bytes(), conflict.encode())
            self.assertEqual(subprocess.check_output([*git, "show", ":preview"]), intermediate.encode())

    def test_dll_closure_handles_cycles_and_rejects_missing_dependencies(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "bin").mkdir()
            (root / "System32").mkdir()
            for name in ["a.dll", "b.dll"]:
                (root / "bin" / name).touch()
            (root / "System32/kernel32.dll").touch()
            imports = {"engine.dll": "DLL Name: a.dll\nDLL Name: kernel32.dll",
                       "a.dll": "DLL Name: b.dll", "b.dll": "DLL Name: a.dll"}
            def inspect(args, **_):
                return imports[Path(args[-1]).name]
            with patch.object(build.os, "environ", {**os.environ, "SystemRoot": str(root)}), patch.object(build.subprocess, "check_output", inspect):
                self.assertEqual({p.name for p in build.dll_dependencies(root / "engine.dll", root)}, {"a.dll", "b.dll"})
                imports["b.dll"] = "DLL Name: missing.dll"
                with self.assertRaisesRegex(RuntimeError, "missing.dll"):
                    build.dll_dependencies(root / "engine.dll", root)


if __name__ == "__main__":
    unittest.main()
