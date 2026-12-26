#!/usr/bin/env python3
"""Install a completed bundle without rewriting executables used by a running app."""
from pathlib import Path
import os
import plistlib
import shutil
import subprocess
import sys
from xml.parsers.expat import ExpatError


def bundle_path(path):
    if path.suffix != ".app" or any(parent.is_symlink() for parent in path.parents):
        raise RuntimeError(f"Use a direct .app path without symlinks: {path}")
    return path.parent.resolve(strict=True) / path.name


def require_openroom(app):
    contents = app / "Contents"
    plist = contents / "Info.plist"
    binary = contents / "MacOS/OpenRoom"
    invalid = RuntimeError(f"Expected an OpenRoom app bundle: {app}")
    if (any(path.is_symlink() for path in (app, contents, plist, binary.parent, binary))
            or not plist.is_file() or not binary.is_file() or not os.access(binary, os.X_OK)):
        raise invalid
    try:
        info = plistlib.loads(plist.read_bytes())
    except (ValueError, ExpatError) as error:
        raise invalid from error
    # Match the current and previous IDs accepted by the macOS updater.
    if (not isinstance(info, dict)
            or info.get("CFBundleIdentifier") not in ("local.openroom.desktop", "local.advanced-explorer.desktop")
            or info.get("CFBundleExecutable") != "OpenRoom"
            or info.get("CFBundlePackageType") != "APPL"):
        raise invalid


def install_app(source, destination):
    source, destination = bundle_path(source), bundle_path(destination)
    previous = source.parent / "previous.app"
    if destination == previous or source.is_relative_to(destination) or destination.is_relative_to(source):
        raise RuntimeError(f"Unsafe installation path: {destination}")
    if os.path.lexists(previous):
        raise RuntimeError(f"A previous bundle needs recovery: {previous}")
    require_openroom(source)
    commands = subprocess.check_output(["ps", "-axo", "command="], text=True)
    prefix = str(destination / "Contents") + os.sep
    if any(command.strip().startswith(prefix) for command in commands.splitlines()):
        raise RuntimeError(f"Close {destination.name} and its workers before installing")

    replacing = os.path.lexists(destination)
    if replacing:
        require_openroom(destination)
        destination.rename(previous)
    try:
        # Check what actually moved into private staging before committing to delete it.
        if replacing:
            require_openroom(previous)
        source.rename(destination)
    except BaseException:
        if replacing:
            previous.rename(destination)
        raise
    if replacing:
        shutil.rmtree(previous)


if __name__ == "__main__":
    install_app(Path(sys.argv[1]), Path(sys.argv[2]))
