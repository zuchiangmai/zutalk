"""Validate a built macOS ZuTalk.app bundle's plist, helpers, and optional isolated launch smoke."""
import argparse
import os
import pathlib
import plistlib
import signal
import subprocess
import sys
import tempfile
import time
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[1]
REQUIRED_PLIST_KEYS = (
    "CFBundleIdentifier",
    "CFBundleExecutable",
    "CFBundleShortVersionString",
    "CFBundleVersion",
    "LSMinimumSystemVersion",
    "NSMicrophoneUsageDescription",
    "NSAudioCaptureUsageDescription",
    "SUPublicEDKey",
)
REQUIRED_EXECUTABLES = (
    "Contents/MacOS/zutalk",
    "Contents/Helpers/zutalk-title",
    "Contents/Helpers/zutalk-handover-08",
)


def workspace_version(root=ROOT):
    return tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]


def validate_bundle(bundle: pathlib.Path, expected_version: str) -> list[str]:
    errors: list[str] = []
    if not bundle.is_dir():
        return [f"bundle directory missing: {bundle}"]

    plist_path = bundle / "Contents" / "Info.plist"
    if not plist_path.is_file():
        errors.append("Contents/Info.plist missing")
    else:
        with plist_path.open("rb") as handle:
            plist = plistlib.load(handle)
        for key in REQUIRED_PLIST_KEYS:
            value = plist.get(key)
            if not isinstance(value, str) or not value.strip():
                errors.append(f"Info.plist missing non-empty {key}")
        if plist.get("CFBundleIdentifier") != "xyz.voice.zutalk":
            errors.append(f"unexpected CFBundleIdentifier: {plist.get('CFBundleIdentifier')!r}")
        if plist.get("CFBundleShortVersionString") != expected_version:
            errors.append(
                f"Info.plist version {plist.get('CFBundleShortVersionString')!r} != {expected_version!r}"
            )
        build_num = plist.get("CFBundleVersion")
        if not (isinstance(build_num, str) and build_num.isdigit() and int(build_num) >= 70):
            errors.append(f"Info.plist CFBundleVersion must be >= 70, got {build_num!r}")

    for rel in REQUIRED_EXECUTABLES:
        target = bundle / rel
        if not target.is_file() or not os.access(target, os.X_OK):
            errors.append(f"missing executable: {rel}")

    return errors


def smoke_bundle(bundle: pathlib.Path, seconds: float = 10.0) -> list[str]:
    binary = bundle / "Contents" / "MacOS" / "zutalk"
    if not binary.is_file() or not os.access(binary, os.X_OK):
        return [f"missing binary for smoke test: {binary}"]

    with tempfile.TemporaryDirectory(prefix="zutalk-smoke-") as temp_home:
        env = dict(os.environ, HOME=temp_home, XDG_DATA_HOME=os.path.join(temp_home, "data"))
        proc = subprocess.Popen(
            [str(binary)],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        try:
            deadline = time.monotonic() + seconds
            while time.monotonic() < deadline:
                code = proc.poll()
                if code is not None:
                    _, stderr = proc.communicate(timeout=2)
                    return [f"exited early with status {code}: {stderr.decode('utf-8', 'replace').strip()}"]
                time.sleep(0.25)

            logs = list(pathlib.Path(temp_home).rglob("zutalk.jsonl"))
            if not logs or not any(p.stat().st_size > 0 for p in logs):
                return ["smoke launch wrote no non-empty zutalk.jsonl"]
            return []
        finally:
            if proc.poll() is None:
                proc.send_signal(signal.SIGINT)
                try:
                    proc.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=2)
            if proc.stdout is not None:
                proc.stdout.close()
            if proc.stderr is not None:
                proc.stderr.close()


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Validate a built macOS ZuTalk.app bundle.")
    parser.add_argument("bundle", type=pathlib.Path)
    parser.add_argument("--version", default=workspace_version())
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument("--smoke-seconds", type=float, default=10.0)
    args = parser.parse_args(argv)

    errors = validate_bundle(args.bundle, args.version)
    if not errors and args.smoke:
        errors.extend(smoke_bundle(args.bundle, seconds=args.smoke_seconds))
    if errors:
        for err in errors:
            print(f"bundle validation failed: {err}", file=sys.stderr)
        return 1
    print(f"ok: validated {args.bundle} ({args.version})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
