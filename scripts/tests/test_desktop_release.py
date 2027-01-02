import hashlib
import pathlib
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
import desktop_release as release


class DesktopRelease(unittest.TestCase):
    def test_channel_requires_matching_semver(self):
        self.assertEqual(release.channel("v1.2.3", "1.2.3"), "stable")
        self.assertEqual(release.channel("v1.2.3-beta.2", "1.2.3-beta.2"), "beta")
        for tag in ("v1.2.3-beta.01", "v1.2.3-test", "v01.2.3", "v1.2.3-rc.0"):
            with self.assertRaises(SystemExit):
                release.channel(tag, tag[1:])
        with self.assertRaises(SystemExit):
            release.channel("v1.2.4", "1.2.3")

    def test_only_the_exact_build_can_be_signed(self):
        data = dict(status="completed", event="push", conclusion="success", path=release.WORKFLOW,
                    head_branch="v1.2.3", head_sha="abc", head_repository=dict(full_name=release.REPO))
        release.validate_run(data, "v1.2.3", "abc")
        for k, v in dict(status="in_progress", event="pull_request", conclusion="failure", path="other.yml",
                         head_branch="main", head_sha="other", head_repository=dict(full_name="fork")).items():
            with self.assertRaises(SystemExit):
                release.validate_run({**data, k: v}, "v1.2.3", "abc")

    @patch.object(release, "gh")
    def test_artifacts_are_isolated_by_platform(self, gh):
        expected = release.packages("1.2.3")

        def download(*args):
            source = args[-1]
            for name in expected[source.name]:
                (source / name).write_bytes(b"package")

        gh.side_effect = download
        with tempfile.TemporaryDirectory() as tmp:
            folder = pathlib.Path(tmp)
            release.download(123, folder, "1.2.3")
            release.verify_files(folder, expected["macos"] + expected["windows"])
            with self.assertRaises(SystemExit):
                release.verify_files(folder, expected["macos"])
            (folder / expected["windows"][0]).write_bytes(b"")
            with self.assertRaises(SystemExit):
                release.verify_files(folder, expected["macos"] + expected["windows"])

    @patch.object(release, "run", return_value="moved")
    def test_moved_tag_rejected(self, run):
        with self.assertRaises(SystemExit):
            release.check_remote_tag("v1.2.3", "abc")

    @patch.object(release, "run", return_value="--app-version")
    def test_signing_uses_same_python_and_only_update_packages(self, run):
        folder = pathlib.Path("artifacts")
        release.sign(folder, "1.2.3")
        self.assertEqual(run.call_args.args, (sys.executable, "scripts/updates.py", folder))
        self.assertEqual([call.args[-1].name for call in run.call_args_list if "env" in call.kwargs],
                         ["ZuTalk.app.tar.gz", "ZuTalk_1.2.3_x64-setup.exe"])

    @patch.object(release, "gh", return_value='[{"tagName":"beta"}]')
    def test_beta_cannot_replace_latest(self, gh):
        release.publish(pathlib.Path("scripts/tests"), "v1.2.3-beta.2", "beta")
        self.assertIn("--prerelease", gh.call_args_list[0].args)
        self.assertIn("--latest=false", gh.call_args_list[0].args)
        self.assertEqual(gh.call_args.args[:3], ("release", "upload", "beta"))

    @patch.object(release, "gh")
    def test_stable_requires_legacy_feed(self, gh):
        with tempfile.TemporaryDirectory() as tmp:
            folder = pathlib.Path(tmp)
            feed = folder / "appcast.xml"
            feed.write_text("invalid")
            with self.assertRaises(SystemExit):
                release.publish(folder, "v1.2.3", "stable")
            feed.write_text('<enclosure sparkle:edSignature="test"/>')
            with self.assertRaises(SystemExit):
                release.publish(folder, "v1.2.3", "stable")
            feed.write_text('<enclosure sparkle:edSignature="test"/><!-- sparkle-signatures: test -->')
            with self.assertRaises(SystemExit):
                release.publish(folder, "v1.2.3", "stable")
            with patch.object(release, "BRIDGE_SHA256", hashlib.sha256(feed.read_bytes()).hexdigest()):
                release.publish(folder, "v1.2.3", "stable")
            self.assertIn(feed, gh.call_args.args)
            self.assertEqual(gh.call_args.args.count(folder / "release-notes.txt"), 1)
            self.assertIn("--latest", gh.call_args.args)

    @patch.object(release, "run", side_effect=["v1.1.0\nv1.1.0-beta.1\nv1.0.0", "- 修复录音"])
    def test_notes_include_changes_since_stable(self, run):
        self.assertEqual(release.release_notes("v1.1.0"), "- 修复录音\n")
        self.assertEqual(run.call_args.args[-1], "v1.0.0..v1.1.0")
