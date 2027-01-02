import os
import pathlib
import plistlib
import stat
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
import validate_desktop_bundle as mod


def make_executable(path: pathlib.Path, body: str = "#!/bin/sh\nexit 0\n") -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


def make_bundle(root: pathlib.Path, version: str = "0.9.40", overrides=None) -> pathlib.Path:
    bundle = root / "ZuTalk.app"
    plist = {
        "CFBundleIdentifier": "xyz.voice.zutalk",
        "CFBundleExecutable": "zutalk",
        "CFBundleShortVersionString": version,
        "CFBundleVersion": "75",
        "LSMinimumSystemVersion": "12.5",
        "NSMicrophoneUsageDescription": "Microphone needed",
        "NSAudioCaptureUsageDescription": "System audio needed",
        "SUPublicEDKey": "example-ed-key",
    }
    if overrides:
        plist.update(overrides)
    plist_path = bundle / "Contents" / "Info.plist"
    plist_path.parent.mkdir(parents=True, exist_ok=True)
    with plist_path.open("wb") as handle:
        plistlib.dump(plist, handle)
    for rel in mod.REQUIRED_EXECUTABLES:
        make_executable(bundle / rel)
    return bundle


class ValidateDesktopBundleTests(unittest.TestCase):
    def test_valid_bundle_passes(self):
        with tempfile.TemporaryDirectory() as tmp:
            bundle = make_bundle(pathlib.Path(tmp))
            self.assertEqual(mod.validate_bundle(bundle, "0.9.40"), [])

    def test_missing_helper_and_wrong_version_fail(self):
        with tempfile.TemporaryDirectory() as tmp:
            bundle = make_bundle(pathlib.Path(tmp), version="0.9.39")
            (bundle / "Contents/Helpers/zutalk-handover-08").unlink()
            errors = mod.validate_bundle(bundle, "0.9.40")
            self.assertTrue(any("0.9.39" in e for e in errors), errors)
            self.assertTrue(any("zutalk-handover-08" in e for e in errors), errors)

    def test_missing_usage_description_and_low_build_number_fail(self):
        with tempfile.TemporaryDirectory() as tmp:
            bundle = make_bundle(
                pathlib.Path(tmp),
                overrides={"CFBundleVersion": "68", "NSAudioCaptureUsageDescription": ""},
            )
            errors = mod.validate_bundle(bundle, "0.9.40")
            self.assertTrue(any("NSAudioCaptureUsageDescription" in e for e in errors), errors)
            self.assertTrue(any("CFBundleVersion" in e for e in errors), errors)

    def test_smoke_succeeds_when_binary_writes_log_and_stays_alive(self):
        with tempfile.TemporaryDirectory() as tmp:
            bundle = make_bundle(pathlib.Path(tmp))
            script = (
                "#!/bin/sh\n"
                "mkdir -p \"$HOME/Library/Application Support/xyz.voice.zutalk/logs\"\n"
                "echo '{\"event\":\"app.start\"}' > \"$HOME/Library/Application Support/xyz.voice.zutalk/logs/zutalk.jsonl\"\n"
                "trap 'exit 0' INT\n"
                "while :; do sleep 0.1; done\n"
            )
            make_executable(bundle / "Contents/MacOS/zutalk", script)
            self.assertEqual(mod.smoke_bundle(bundle, seconds=0.6), [])

    def test_smoke_fails_on_early_exit(self):
        with tempfile.TemporaryDirectory() as tmp:
            bundle = make_bundle(pathlib.Path(tmp))
            make_executable(bundle / "Contents/MacOS/zutalk", "#!/bin/sh\necho boom >&2\nexit 1\n")
            errors = mod.smoke_bundle(bundle, seconds=0.6)
            self.assertTrue(any("exited early" in e for e in errors), errors)


if __name__ == "__main__":
    unittest.main()
