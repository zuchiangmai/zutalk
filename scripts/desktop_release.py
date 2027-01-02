"""Validate desktop builds, then sign and publish from the release Mac only."""
import argparse
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[1]
REPO = "zuchiangmai/ZuTalk"
BRIDGE_SHA256 = "51e66ebf905b7b2ad2966045cb5ed76ed08801560a1586a9eb2e21e0fe9ab93a"
WORKFLOW = ".github/workflows/desktop-release.yml"
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
NUMBER = r"(?:0|[1-9][0-9]*)"
STABLE = rf"v{NUMBER}\.{NUMBER}\.{NUMBER}"
BETA = rf"{STABLE}-beta\.{NUMBER}"


def channel(tag, version):
    if tag != f"v{version}" or not re.fullmatch(rf"(?:{STABLE}|{BETA})", tag):
        raise SystemExit("Expected vX.Y.Z or vX.Y.Z-beta.N matching Cargo.toml")
    return "beta" if "-beta." in tag else "stable"


def run(*args, **kwargs):
    return subprocess.run(args, cwd=ROOT, check=True, text=True, stdout=subprocess.PIPE, **kwargs).stdout.strip()


def gh(*args):
    return run("gh", *args, "--repo", REPO)


def validate_run(data, tag, commit):
    if not (data["status"] == "completed" and data["event"] == "push" and data["conclusion"] == "success"
            and data["path"] == WORKFLOW and data["head_branch"] == tag
            and data["head_sha"] == commit and data["head_repository"]["full_name"].lower() == REPO.lower()):
        raise SystemExit("Expected a successful desktop workflow on this exact repository tag and commit")


def update_files(version):
    return ["ZuTalk.app.tar.gz", f"ZuTalk_{version}_x64-setup.exe"]


def packages(version):
    mac, windows = update_files(version)
    return {"macos": [mac, f"ZuTalk_{version}_universal.dmg"], "windows": [windows]}


def verify_files(folder, expected):
    if sorted(p.name for p in folder.iterdir()) != sorted(expected):
        raise SystemExit("Missing, duplicate or unexpected package")
    for p in folder.iterdir():
        if p.is_symlink() or not p.is_file() or not p.stat().st_size:
            raise SystemExit("Invalid package")


def download(run_id, folder, version):
    for platform, expected in packages(version).items():
        source = folder / platform
        source.mkdir()
        gh("run", "download", str(run_id), "--name", f"desktop-{platform}", "--dir", source)
        verify_files(source, expected)
        for name in expected:
            (source / name).rename(folder / name)
        source.rmdir()


def check_remote_tag(tag, commit):
    remote = run("gh", "api", f"repos/{REPO}/commits/refs/tags/{tag}", "--jq", ".sha")
    if remote != commit:
        raise SystemExit("Remote release tag no longer matches the verified build")


def release_notes(tag):
    tags = run("git", "tag", "--merged", tag, "--sort=-version:refname").splitlines()
    previous = next((v for v in tags if v != tag and re.fullmatch(STABLE, v)), None)
    if not previous:
        raise SystemExit("Fetch the previous stable tag before generating notes")
    notes = run("git", "log", "--no-merges", "--format=- %s", f"{previous}..{tag}")
    if not notes:
        raise SystemExit("No release notes")
    return notes + "\n"


def sign(folder, version):
    if "--app-version" not in run("cargo", "tauri", "signer", "sign", "--help"):
        raise SystemExit("Install a Tauri CLI with signer sign --app-version")
    key = run("security", "find-generic-password", "-s", "zutalk-update", "-w")
    env = dict(os.environ, TAURI_SIGNING_PRIVATE_KEY=key, TAURI_SIGNING_PRIVATE_KEY_PASSWORD="")
    for name in update_files(version):
        run("cargo", "tauri", "signer", "sign", "--app-version", version, folder / name, env=env)
    run(sys.executable, "scripts/updates.py", folder)


def publish(folder, tag, track):
    release = ["release", "create", tag, "--verify-tag", "--title", f"ZuTalk {tag}",
               "--notes-file", folder / "release-notes.txt"]
    version = tag.removeprefix("v")
    assets = [folder / name for names in packages(version).values() for name in names]
    assets.extend(folder / (name + ".sig") for name in update_files(version))
    assets.append(folder / "latest.json")
    if track == "stable":
        gh("release", "download", "--pattern", "appcast.xml", "--dir", folder)
        feed = folder / "appcast.xml"
        content = feed.read_bytes()
        if (b"sparkle:edSignature=" not in content or b"<!-- sparkle-signatures:" not in content
                or hashlib.sha256(content).hexdigest() != BRIDGE_SHA256):
            raise SystemExit("Missing or changed signed Sparkle bridge from v0.9.40")
        gh(*release, "--latest", *assets, feed)
    else:
        gh(*release, "--prerelease", "--latest=false", *assets)
        pointer = folder / "latest.json"
        tags = json.loads(gh("release", "list", "--limit", "1000", "--json", "tagName"))
        if any(row["tagName"] == "beta" for row in tags):
            gh("release", "upload", "beta", pointer, "--clobber")
        else:
            gh("release", "create", "beta", "--target", run("git", "rev-parse", "HEAD"),
               "--prerelease", "--latest=false", "--title", "ZuTalk Beta", "--notes", "Beta feed", pointer)


def main():
    parser = argparse.ArgumentParser()
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--check-tag")
    group.add_argument("--run", type=int)
    parser.add_argument("--publish", action="store_true")
    args = parser.parse_args()
    tag = args.check_tag or f"v{VERSION}"
    track = channel(tag, VERSION)
    if args.check_tag:
        return
    if run("git", "status", "--porcelain") or run("git", "rev-parse", f"{tag}^{{commit}}") != run("git", "rev-parse", "HEAD"):
        raise SystemExit("Use a clean checkout at the release tag")
    data = json.loads(run("gh", "api", f"repos/{REPO}/actions/runs/{args.run}"))
    commit = run("git", "rev-parse", "HEAD")
    validate_run(data, tag, commit)
    check_remote_tag(tag, commit)
    with tempfile.TemporaryDirectory() as temp:
        folder = pathlib.Path(temp)
        download(args.run, folder, VERSION)
        notes = release_notes(tag)
        print(tag, track, notes, sep="\n")
        if args.publish:
            (folder / "release-notes.txt").write_text(notes, encoding="utf-8")
            check_remote_tag(tag, commit)
            sign(folder, VERSION)
            publish(folder, tag, track)


if __name__ == "__main__":
    main()
