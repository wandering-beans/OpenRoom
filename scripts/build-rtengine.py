#!/usr/bin/env python3
"""Build the pinned engine and the small OpenRoom C ABI, without RawTherapee's UI."""
import filecmp
import json
from contextlib import contextmanager
import platform
import re
import time
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def run(*args, **kwargs):
    subprocess.run(args, check=True, stdout=sys.stderr, **kwargs)


@contextmanager
def build_lock(path):
    # Lock one byte without truncating a file another Cargo process has locked.
    with path.open("a+b") as lock:
        if os.name == "nt":
            import msvcrt
            while True:
                lock.seek(0)
                try:
                    msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
                    break
                except OSError as error:
                    if error.errno not in (13, 36):
                        raise
                    time.sleep(.1)
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            yield
        finally:
            if os.name == "nt":
                lock.seek(0)
                msvcrt.locking(lock.fileno(), msvcrt.LK_UNLCK, 1)


def windows_prefix():
    prefix = os.environ.get("OPENROOM_MSYS2_PREFIX")
    if not prefix:
        raise RuntimeError("Set OPENROOM_MSYS2_PREFIX to the MSYS2 UCRT64 directory")
    prefix = Path(prefix).resolve()
    if not (prefix / "bin/g++.exe").is_file():
        raise RuntimeError("MSYS2 UCRT64 GCC is missing")
    if platform.machine().lower() not in ("amd64", "x86_64"):
        raise RuntimeError("The Windows native build currently requires x86_64")
    os.environ["PATH"] = os.pathsep.join([str(prefix / "bin"), os.environ["PATH"], str(prefix.parent / "usr/bin")])
    return prefix


def dll_dependencies(library, prefix):
    # Copy only the transitive runtime dependencies, never the whole compiler bin directory.
    pending, found = [library], {}
    system = Path(os.environ["SystemRoot"]) / "System32"
    while pending:
        current = pending.pop()
        output = subprocess.check_output([str(prefix / "bin/objdump.exe"), "-p", str(current)], text=True)
        for name in re.findall(r"DLL Name: (\S+)", output):
            key = name.lower()
            if key in found or key.startswith(("api-ms-win-", "ext-ms-win-")):
                continue
            dependency = prefix / "bin" / name
            if dependency.is_file():
                found[key] = dependency
                pending.append(dependency)
            elif not (system / name).is_file():
                raise RuntimeError(f"Missing runtime DLL: {name}")
    return list(found.values())


def main():
    root = Path(__file__).resolve().parents[1]
    bridge = root / "native/rtengine"
    pin = json.loads((bridge / "source.json").read_text())
    cache = root / ".tools/rtengine"
    source = cache / "source"
    build = cache / "build"
    cache.mkdir(parents=True, exist_ok=True)
    with build_lock(cache / "build.lock"):
        build_engine(root, bridge, pin, cache, source, build)


def apply_patch(source, patch, *, verify_combined=False, include=()):
    git = ["git", "-C", str(source), "apply", *(f"--include={path}" for path in include)]
    data = patch.read_bytes().replace(b'\r\n', b'\n')
    def applies(content, *flags):
        return subprocess.run([*git, "--check", *flags, "-"], input=content, capture_output=True).returncode == 0
    if applies(data, "--reverse"):
        return
    pending = [data]
    if not applies(data):
        # Older build trees can contain whole files and individual hunks from a previous patch.
        pending = []
        for section in filter(None, re.split(rb"(?m)(?=^diff --git )", data)):
            if applies(section, "--reverse"):
                continue
            header, *hunks = re.split(rb"(?m)(?=^@@ )", section)
            if not hunks or applies(section):
                pending.append(section)
            else:
                pending.extend(header + hunk for hunk in hunks if not applies(header + hunk, "--reverse"))
        # A later patch in an existing build may already have changed an
        # earlier hunk's context. Only skip it when the final tree is checked.
        if verify_combined:
            pending = [change for change in pending if applies(change)]
        else:
            for change in pending:
                subprocess.run([*git, "--check", "-"], input=change, check=True)
    for change in pending:
        subprocess.run([*git, "-"], input=change, check=True)


def apply_engine_patches(source, patches):
    # The viewport patch extends the existing floating-point and lens patches. Compare the
    # working tree with their combined result without touching the pinned checkout's index.
    git = ["git", "-C", str(source)]
    with tempfile.TemporaryDirectory() as directory:
        env = {**os.environ, "GIT_INDEX_FILE": str(Path(directory) / "index")}
        def stage(patch):
            subprocess.run([*git, "apply", "--cached", "-"], env=env, check=True,
                           input=patch.read_bytes().replace(b'\r\n', b'\n'))
        def changed(*paths):
            names = subprocess.check_output([*git, "diff", "--name-only", "-z", "--", *paths], env=env)
            return set(os.fsdecode(names).split("\0")[:-1])

        subprocess.run([*git, "read-tree", "HEAD"], env=env, check=True)
        for patch in patches:
            stage(patch)
        pending = changed()
        if not pending:
            return
        # Replaying a replaced insertion can duplicate it when a third patch
        # updates the same file. Resume each file from its last exact match.
        # Only compare intermediate states when upgrading an existing cache.
        resume = {}
        if subprocess.run([*git, "diff", "--quiet", "HEAD", "--", *pending], env=env).returncode:
            subprocess.run([*git, "read-tree", "HEAD"], env=env, check=True)
            for index, patch in enumerate(patches, 1):
                stage(patch)
                for path in pending - changed(*pending):
                    resume[path] = index
        for index, patch in enumerate(patches):
            include = [path for path in pending if resume.get(path, 0) <= index]
            if include:
                apply_patch(source, patch, verify_combined=True, include=include)
        if changed():
            raise RuntimeError("rtengine source has changes outside the recorded patches")


def build_engine(root, bridge, pin, cache, source, build):
    if not source.exists():
        local = os.environ.get("OPENROOM_RTENGINE_SOURCE")
        if local:
            shutil.copytree(local, source)
        else:
            run("git", "-c", "core.autocrlf=false", "clone", "--no-checkout", pin["repository"], str(source))
        run("git", "-C", str(source), "config", "core.autocrlf", "false")
        run("git", "-C", str(source), "checkout", "--detach", pin["commit"])
    actual = subprocess.check_output(["git", "-C", str(source), "rev-parse", "HEAD"], text=True).strip()
    if actual != pin["commit"]:
        raise RuntimeError("rtengine source does not match native/rtengine/source.json")
    apply_engine_patches(source, [bridge / name for name in
                         ("float-preview.patch", "metadata-time.patch", "lens-candidates.patch",
                          "preview-region.patch", "lens-map.patch", "lens-batch.patch", "denoise-region.patch",
                          "decoded-thumbnail.patch", "mosaic-prepare.patch", "amaze-tiles.patch",
                          "lens-rgb.patch", "portrait-preview.patch", "nikon-he.patch",
                          "linear-preview.patch", "fit-preview.patch", "sensor-preview.patch",
                          "zoom-preview.patch")])
    common = ["-DCMAKE_BUILD_TYPE=Release", "-DCMAKE_POSITION_INDEPENDENT_CODE=ON",
        "-DOPENROOM_ENGINE_ONLY=ON", f"-DOPENROOM_BRIDGE_DIR={bridge.as_posix()}",
        "-DWITH_SYSTEM_FMT=ON", "-DWITH_SYSTEM_LIBRAW=ON", "-DWITH_JXL=OFF",
        "-DWITH_LTO=OFF", "-DPROC_TARGET_NUMBER=0"]
    if os.name == "nt":
        prefix = windows_prefix()
        build = cache / "build-windows-x86_64"
        common += [f"-DCMAKE_PREFIX_PATH={prefix.as_posix()}",
            f"-DCMAKE_C_COMPILER={prefix.as_posix()}/bin/gcc.exe",
            f"-DCMAKE_CXX_COMPILER={prefix.as_posix()}/bin/g++.exe"]
        library = build / "openroom_rtengine.dll"
    elif sys.platform == "darwin":
        prefix = subprocess.check_output(["brew", "--prefix"], text=True).strip()
        omp = Path(prefix) / "opt/libomp"
        common += ["-DOSX_DEV_BUILD=ON", f"-DLOCAL_PREFIX={prefix}",
            "-DCMAKE_OSX_DEPLOYMENT_TARGET=14.0",
            "-DOpenMP_C_FLAGS=-Xpreprocessor -fopenmp", "-DOpenMP_CXX_FLAGS=-Xpreprocessor -fopenmp",
            "-DOpenMP_C_LIB_NAMES=omp", "-DOpenMP_CXX_LIB_NAMES=omp",
            f"-DOpenMP_omp_LIBRARY={omp}/lib/libomp.dylib",
            f"-DOpenMP_C_INCLUDE_DIR={omp}/include", f"-DOpenMP_CXX_INCLUDE_DIR={omp}/include"]
        library = build / "libopenroom_rtengine.dylib"
    elif sys.platform == "linux":
        build = cache / "build-linux"
        common += ["-DUSE_LIBCANBERRA=OFF", "-DWITH_SYSTEM_FMT=OFF"]
        # Upstream pins fmt by commit. A shallow fetch can omit that commit.
        fmt = cache / "fmt"
        fmt_commit = "e424e3f2e607da02742f73db84873b8084fc714c"
        if not (fmt / ".git").is_dir():
            run("git", "init", str(fmt))
        if subprocess.run(["git", "-C", str(fmt), "cat-file", "-e", fmt_commit], capture_output=True).returncode:
            run("git", "-C", str(fmt), "fetch", "--depth=1", "https://github.com/fmtlib/fmt", fmt_commit)
        run("git", "-C", str(fmt), "checkout", "--detach", fmt_commit)
        run("git", "-C", str(fmt), "diff", "--exit-code", "HEAD")
        common.append(f"-DFETCHCONTENT_SOURCE_DIR_FMT={fmt.as_posix()}")
        if subprocess.run(["pkg-config", "--atleast-version=0.21", "libraw_r"]).returncode:
            common.append("-DWITH_SYSTEM_LIBRAW=OFF")
        library = build / "libopenroom_rtengine.so"
    else:
        raise RuntimeError(f"Unsupported rtengine platform: {sys.platform}")
    run("cmake", "-S", str(source), "-B", str(build), "-G", "Ninja", *common)
    run("cmake", "--build", str(build), "--target", "openroom_rtengine", "--parallel", "4")
    data = cache / "data"
    data.mkdir(exist_ok=True)
    shutil.copy2(source / "rtengine/camconst.json", data)
    for name in ["iccprofiles", "dcpprofiles"]:
        shutil.copytree(source / "rtdata" / name, data / name, dirs_exist_ok=True)
    from lensfun_data import name_index, profiles
    lens_dir = data / "lensfun"
    lens_dir.mkdir(exist_ok=True)
    files = profiles()
    index = data / "lens-names.tsv"
    names = name_index(files)
    if not index.is_file() or index.read_bytes() != names:
        index.write_bytes(names)
    for name, contents in files.items():
        target = lens_dir / name
        if not target.is_file() or target.read_bytes() != contents:
            target.write_bytes(contents)
    for old in lens_dir.glob("*.xml"):
        if old.name not in files:
            old.unlink()
    dependencies = dll_dependencies(library, prefix) if os.name == "nt" else []
    for dependency in dependencies:
        destination = library.parent / dependency.name
        if not destination.is_file() or not filecmp.cmp(dependency, destination, shallow=False):
            shutil.copy2(dependency, destination)
    print(json.dumps({"library": str(library), "data": str(data),
                      "runtime": [str(library.parent / dll.name) for dll in dependencies]}))


if __name__ == "__main__":
    main()
