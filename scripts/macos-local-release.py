#!/usr/bin/env python3
"""Build a signed macOS Beta on a Mac and publish it from a Linux build host, without CI.

The showstopper path: a critical fix reaches installed Macs in minutes instead of
waiting for the GitHub-hosted build and its verification shards.

  macos-local-release.py build --source <sha|main> [--work DIR] [--keychain PATH]
                               [--remote NAME] [--build-number N] [--stage]
      On the Mac. Checks out the source in a worktree under --work, assembles the
      pinned libmpv runtime (scripts/generate-macos-runtime.py, the same pins the
      hosted workflow uses), unlocks the persistent signing keychain with the password
      kept in the login keychain, runs scripts/build-macos-preview.sh with the
      persistent self-signed identity, and verifies the result exactly as the
      publisher will: codesign --verify --deep --strict, signing.txt mode, identity and
      designated requirement, scripts/check-macos-update-bundle.py and Info.plist
      OKPSourceSHA. Prints version, build and SHA-256. With --stage it uploads the
      receipt (the ZIP, its checksum list, source-sha.txt, signing.txt and the logs) as
      ok-player/macos/staging/<sha>/receipt.tar plus a receipt.tar.sha256 sidecar.

  macos-local-release.py publish --source <sha> [--keep-staging]
      On the build host. Downloads the staged receipt, checks it against the sidecar,
      runs scripts/publish-macos-beta.py on it and deletes the staging objects.

Credentials never appear on the command line or in output. publish reads
OKP_GPG_PRIVATE_KEY, OKP_GPG_PASSPHRASE, R2_ENDPOINT, R2_ACCESS_KEY_ID and
R2_SECRET_ACCESS_KEY from the environment only. build --stage takes each R2 value from
its environment variable or, when that is unset, from a generic-password item in the
signing keychain (service ok-player-r2, accounts endpoint, access-key-id,
secret-access-key). A missing credential stops the run before anything is built or
uploaded. Both sides need boto3 >= 1.35.6: older releases reject put_object's
IfNoneMatch, which the publisher uses for immutable objects.

Runs with Python 3.9, the version Xcode ships. macos/README.md has the one-time setup.
"""
import argparse
import hashlib
import importlib.util
import io
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

SCRIPTS = Path(__file__).resolve().parent
REPO = SCRIPTS.parent
FULL_SHA = re.compile(r"[0-9a-f]{40}")
ABBREVIATED_SHA = re.compile(r"[0-9a-f]{7,40}")
STAGING_PREFIX = "ok-player/macos/staging"
RECEIPT = "receipt.tar"
RECEIPT_MEMBER = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*")
RECEIPT_LIMIT = 1024 * 1024 * 1024
APP = "OK Player.app"
DEFAULT_WORK = Path.home() / "Library/Caches/ok-player-local-release"
DEFAULT_KEYCHAIN = Path.home() / "Library/Keychains/ok-player-signing.keychain-db"
KEYCHAIN_PASSWORD_SERVICE = "ok-player-signing-keychain"
KEYCHAIN_PASSWORD_ACCOUNT = "ok-player-signing"
R2_SERVICE = "ok-player-r2"
R2_ACCOUNTS = (("R2_ENDPOINT", "endpoint"), ("R2_ACCESS_KEY_ID", "access-key-id"),
               ("R2_SECRET_ACCESS_KEY", "secret-access-key"))
PUBLISH_CREDENTIALS = ("OKP_GPG_PRIVATE_KEY", "OKP_GPG_PASSPHRASE", "R2_ENDPOINT",
                       "R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY")
# The first botocore release whose S3 model has PutObject IfNoneMatch.
MIN_BOTO3 = (1, 35, 6)
WORKFLOW = ".github/workflows/macos-player-preview.yml"


class ReleaseError(Exception):
    """A refusal with a message that is safe to print: it never contains a secret."""


def load(name, directory=SCRIPTS):
    """A script as a module (their file names are not importable names)."""
    path = Path(directory) / name
    spec = importlib.util.spec_from_file_location(name.replace("-", "_").replace(".py", ""), path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# Pure parts -------------------------------------------------------------------------

def parse_source(value):
    """`main` or a lowercase hex commit, abbreviated or full."""
    value = value.strip()
    if value == "main":
        return value
    if ABBREVIATED_SHA.fullmatch(value):
        return value
    raise ReleaseError(f"--source must be `main` or a commit SHA, not {value!r}")


def require_full_sha(value):
    if not FULL_SHA.fullmatch(value or ""):
        raise ReleaseError(f"Expected a full 40-character lowercase commit SHA, not {value!r}")
    return value


def staging_keys(source):
    """The R2 keys of a staged receipt and its checksum sidecar."""
    prefix = f"{STAGING_PREFIX}/{require_full_sha(source)}"
    return f"{prefix}/{RECEIPT}", f"{prefix}/{RECEIPT}.sha256"


def sidecar(data):
    """The sidecar for receipt bytes, in `shasum -a 256` format."""
    return f"{hashlib.sha256(data).hexdigest()}  {RECEIPT}\n".encode()


def verify_receipt(data, sidecar_bytes):
    """The receipt's SHA-256 when it matches its sidecar; a refusal otherwise."""
    fields = sidecar_bytes.decode("ascii", "replace").split()
    if len(fields) != 2 or fields[1] != RECEIPT or not re.fullmatch(r"[0-9a-f]{64}", fields[0]):
        raise ReleaseError("The staged receipt.tar.sha256 sidecar is malformed")
    actual = hashlib.sha256(data).hexdigest()
    if actual != fields[0]:
        raise ReleaseError(f"The staged receipt is corrupt: SHA-256 {actual}, sidecar {fields[0]}")
    return actual


def missing(names, env):
    """The names among NAMES that ENV lacks. OKP_GPG_PASSPHRASE may be empty, not unset."""
    return [name for name in names
            if name not in env or (not env[name] and name != "OKP_GPG_PASSPHRASE")]


def require_publish_credentials(env):
    absent = missing(PUBLISH_CREDENTIALS, env)
    if absent:
        raise ReleaseError("Missing credentials in the environment: " + ", ".join(absent)
                           + ". Nothing was downloaded or published.")


def r2_credentials(env, lookup):
    """R2 credentials from ENV, falling back per value to LOOKUP(account) (a keychain item)."""
    values, absent = {}, []
    for variable, account in R2_ACCOUNTS:
        value = env.get(variable) or lookup(account)
        if value:
            values[variable] = value
        else:
            absent.append(f"{variable} (or keychain item service {R2_SERVICE}, account {account})")
    if absent:
        raise ReleaseError("Missing R2 credentials: " + "; ".join(absent)
                           + ". Nothing was built or uploaded. macos/README.md shows how to add them.")
    return values


def version_tuple(version):
    parts = re.findall(r"\d+", version)[:3]
    return tuple(int(part) for part in parts) + (0,) * (3 - len(parts))


def boto3_supports_conditional_put(version):
    """True when this boto3 version's put_object accepts IfNoneMatch."""
    return version_tuple(version) >= MIN_BOTO3


def require_boto3():
    try:
        import boto3
    except ImportError:
        raise ReleaseError("boto3 is not installed for this Python; macos/README.md shows the venv") from None
    if not boto3_supports_conditional_put(boto3.__version__):
        raise ReleaseError(f"boto3 {boto3.__version__} is too old: put_object needs IfNoneMatch, "
                           f"boto3 >= {'.'.join(map(str, MIN_BOTO3))}")


def workflow_value(text, name):
    """An `env:` value from the hosted workflow, such as RUST_TOOLCHAIN."""
    values = re.findall(rf"^\s+{re.escape(name)}:\s*['\"]?([^'\"\s#]+)", text, re.MULTILINE)
    if len(set(values)) != 1:
        raise ReleaseError(f"{WORKFLOW} does not define exactly one {name}")
    return values[0]


def receipt_files(directory):
    """The top-level regular files of a build output: everything but the app bundle."""
    files = sorted(path.name for path in Path(directory).iterdir()
                   if path.is_file() and not path.is_symlink())
    for name in files:
        if not RECEIPT_MEMBER.fullmatch(name):
            raise ReleaseError(f"Unexpected file name in the build output: {name!r}")
    if "ok-player-macos-arm64.zip" not in files:
        raise ReleaseError("The build output has no ok-player-macos-arm64.zip")
    return files


def pack_receipt(directory):
    """An uncompressed tar of the receipt files with neutral owners and times."""
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w", format=tarfile.PAX_FORMAT) as archive:
        for name in receipt_files(directory):
            data = (Path(directory) / name).read_bytes()
            info = tarfile.TarInfo(name)
            info.size, info.mode = len(data), 0o644
            archive.addfile(info, io.BytesIO(data))
    return buffer.getvalue()


def unpack_receipt(data, destination):
    """Extract flat regular files only; anything else is refused before writing."""
    destination = Path(destination)
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
        members = archive.getmembers()
        for member in members:
            if not member.isfile() or not RECEIPT_MEMBER.fullmatch(member.name):
                raise ReleaseError(f"The staged receipt holds an unexpected entry: {member.name!r}")
        names = [member.name for member in members]
        if len(set(names)) != len(names):
            raise ReleaseError("The staged receipt holds duplicate entries")
        for member in members:
            (destination / member.name).write_bytes(archive.extractfile(member).read())
    return sorted(names)


def build_parser():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    build = commands.add_parser("build", help="build, sign and verify on the Mac")
    build.add_argument("--source", required=True, type=argument(parse_source),
                       help="`main` or a commit SHA")
    build.add_argument("--work", type=Path, default=DEFAULT_WORK,
                       help="worktree, runtime, Cargo target and output (default: %(default)s)")
    build.add_argument("--keychain", type=Path, default=DEFAULT_KEYCHAIN,
                       help="persistent signing keychain (default: %(default)s)")
    build.add_argument("--remote", default="origin", help="Git remote that has main (default: origin)")
    build.add_argument("--build-number", default="0", type=lambda v: str(int(v)),
                       help="second part of CFBundleVersion (default 0)")
    build.add_argument("--stage", action="store_true", help="upload the receipt to R2 staging")
    publish = commands.add_parser("publish", help="publish a staged receipt from the build host")
    publish.add_argument("--source", required=True, type=argument(require_full_sha),
                         help="the full source SHA that build --stage printed")
    publish.add_argument("--keep-staging", action="store_true",
                         help="leave the staging objects in place after publication")
    return parser


def argument(parse):
    """PARSE as an argparse type, so a refusal prints its own message."""
    def parse_argument(value):
        try:
            return parse(value)
        except ReleaseError as error:
            raise argparse.ArgumentTypeError(str(error)) from None
    parse_argument.__name__ = parse.__name__
    return parse_argument


# The Mac side -----------------------------------------------------------------------

def run(command, **kwargs):
    return subprocess.run([str(part) for part in command], check=True, **kwargs)


def git(repo, *args):
    return run(["git", "-C", repo, *args], capture_output=True, text=True).stdout.strip()


def resolve_source(repo, source, remote):
    """The full SHA of SOURCE after fetching REMOTE's main."""
    run(["git", "-C", repo, "fetch", "--quiet", remote, "main"])
    ref = f"{remote}/main" if source == "main" else source
    try:
        return git(repo, "rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}")
    except subprocess.CalledProcessError:
        raise ReleaseError(f"{source} is not a commit in this repository after fetching {remote}") from None


def on_main(repo, sha, remote):
    return sha in git(repo, "rev-list", "--first-parent", f"{remote}/main").split()


def prepare_worktree(repo, path, sha):
    if (path / ".git").exists():
        run(["git", "-C", path, "checkout", "--quiet", "--force", "--detach", sha])
        run(["git", "-C", path, "clean", "-fdxq"])
    else:
        path.parent.mkdir(parents=True, exist_ok=True)
        run(["git", "-C", repo, "worktree", "add", "--force", "--detach", path, sha])
    if git(path, "rev-parse", "HEAD") != sha:
        raise ReleaseError(f"The worktree at {path} is not at {sha}")


def keychain_item(service, account, keychain=None):
    """A generic-password value, or None. The value never reaches stdout or a log."""
    command = ["security", "find-generic-password", "-s", service, "-a", account, "-w"]
    if keychain is not None:
        command.append(str(keychain))
    result = subprocess.run(command, capture_output=True, text=True)
    if result.returncode != 0:
        return None
    return result.stdout[:-1] if result.stdout.endswith("\n") else result.stdout


def unlock_signing_keychain(keychain, identity):
    if not keychain.is_file():
        raise ReleaseError(f"The signing keychain {keychain} does not exist; see macos/README.md")
    password = keychain_item(KEYCHAIN_PASSWORD_SERVICE, KEYCHAIN_PASSWORD_ACCOUNT)
    if not password:
        raise ReleaseError(f"No login-keychain item service {KEYCHAIN_PASSWORD_SERVICE}, "
                           f"account {KEYCHAIN_PASSWORD_ACCOUNT} holds the signing keychain password")
    result = subprocess.run(["security", "unlock-keychain", "-p", password, str(keychain)],
                            capture_output=True, text=True)
    if result.returncode != 0:
        raise ReleaseError(f"security unlock-keychain failed for {keychain} (exit {result.returncode})")
    identities = run(["security", "find-identity", "-p", "codesigning", keychain],
                     capture_output=True, text=True).stdout
    if identity not in identities:
        raise ReleaseError(f"{keychain} holds no code-signing identity {identity}")


def build_environment(work, output, keychain, identity, build_number, toolchain):
    env = dict(os.environ)
    env.update({
        "OKP_MPV_PREFIX": str(work / "runtime"),
        "OKP_MACOS_OUTPUT": str(output),
        "CARGO_TARGET_DIR": str(work / "target"),
        "RUSTUP_TOOLCHAIN": toolchain,
        "OKP_MACOS_BUILD_NUMBER": build_number,
        "OKP_SIGNING_MODE": "self-signed",
        "OKP_CODESIGN_IDENTITY": identity,
        "OKP_CODESIGN_KEYCHAIN": str(keychain),
    })
    return env


def verify_output(output, sha, publisher):
    app = output / APP
    run(["codesign", "--verify", "--deep", "--strict", "--verbose=2", app])
    info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    if info.get("OKPSourceSHA") != sha:
        raise ReleaseError(f"Info.plist OKPSourceSHA is {info.get('OKPSourceSHA')!r}, expected {sha}")
    try:
        # The publisher's own admission check: signing.txt mode, identity and designated
        # requirement, SHA256SUMS.txt, the update-capable bundle and the ZIP's Info.plist.
        _, metadata = publisher.describe(output, sha)
    except (KeyError, OSError, ValueError) as error:
        raise ReleaseError(f"The build would be refused by the publisher: {error}") from None
    return metadata


def build(args):
    if sys.platform != "darwin":
        raise ReleaseError("build runs on the Mac build machine")
    publisher = load("publish-macos-beta.py")
    identity = publisher.SIGNING_CERTIFICATE
    work = args.work.expanduser().resolve()
    keychain = args.keychain.expanduser().resolve()
    sha = resolve_source(REPO, args.source, args.remote)
    if args.stage and not on_main(REPO, sha, args.remote):
        raise ReleaseError(f"{sha} is not on the first-parent history of {args.remote}/main; "
                           "only main revisions are staged for Beta")
    unlock_signing_keychain(keychain, identity)
    credentials = None
    if args.stage:
        require_boto3()
        credentials = r2_credentials(os.environ, lambda account: keychain_item(R2_SERVICE, account, keychain))

    src = work / "src"
    prepare_worktree(REPO, src, sha)
    toolchain = workflow_value((src / WORKFLOW).read_text(), "RUST_TOOLCHAIN")
    run(["rustup", "toolchain", "install", toolchain, "--profile", "minimal",
         "--target", "aarch64-apple-darwin"])
    # The source being built names its runtime; a revision from before the pins moved
    # into generate-macos-runtime.py uses this checkout's copy.
    pins = src / "scripts" if (src / "scripts/generate-macos-runtime.py").is_file() else SCRIPTS
    if not load("generate-macos-runtime.py", pins).is_complete(work / "runtime"):
        run([sys.executable, "-I", pins / "generate-macos-runtime.py",
             "--inputs", work / "runtime-inputs", "--prefix", work / "runtime"])

    output = work / "out" / sha
    if output.exists():
        shutil.rmtree(output)
    output.mkdir(parents=True)
    (output / "source-sha.txt").write_text(sha + "\n")
    with (output / "toolchain.txt").open("w") as log:
        for command in (["sw_vers"], ["rustc", "-vV"], ["xcrun", "swiftc", "--version"],
                        ["xcrun", "--sdk", "macosx", "--show-sdk-version"]):
            run(command, stdout=log, stderr=subprocess.STDOUT,
                env={**os.environ, "RUSTUP_TOOLCHAIN": toolchain})
    env = build_environment(work, output, keychain, identity, args.build_number, toolchain)
    run(["bash", src / "scripts/build-macos-preview.sh"], cwd=src, env=env)
    metadata = verify_output(output, sha, publisher)

    print(f"Version {metadata['version']} · Build {metadata['build']} · Source {sha}")
    print(f"{output / metadata['filename']} SHA-256 {metadata['sha256']}")
    if args.stage:
        stage(output, sha, credentials)
    return 0


def store_with(credentials):
    """The publisher's R2 client, given credentials that exist only in this process."""
    common = load("linux-appimage.py")
    os.environ.update(credentials)
    return common.Store()


def stage(output, sha, credentials):
    data = pack_receipt(output)
    tar_key, sidecar_key = staging_keys(sha)
    store = store_with(credentials)
    # The sidecar goes last: its presence means the receipt upload finished.
    store.put(tar_key, data)
    store.put(sidecar_key, sidecar(data))
    print(f"Staged {tar_key} ({len(data)} bytes) SHA-256 {hashlib.sha256(data).hexdigest()}")
    print(f"Publish from the build host: scripts/macos-local-release.py publish --source {sha}")


# The build host side ----------------------------------------------------------------

def publish(args):
    require_publish_credentials(os.environ)
    for tool in ("gpg", "gpgv"):
        if shutil.which(tool) is None:
            raise ReleaseError(f"{tool} is not installed")
    require_boto3()
    common = load("linux-appimage.py")
    store = common.Store()
    tar_key, sidecar_key = staging_keys(args.source)
    marker = store.read(sidecar_key, limit=4096, missing=True)
    if marker is None:
        raise ReleaseError(f"Nothing is staged for {args.source}: {sidecar_key} does not exist")
    data = store.read(tar_key, limit=RECEIPT_LIMIT)
    digest = verify_receipt(data, marker)
    with tempfile.TemporaryDirectory(prefix="okp-macos-local-release-") as work:
        receipt = Path(work) / "receipt"
        receipt.mkdir()
        unpack_receipt(data, receipt)
        print(f"Staged receipt {digest} verified; publishing {args.source}")
        run([sys.executable, SCRIPTS / "publish-macos-beta.py", "--artifact", receipt,
             "--source", args.source])
    if not args.keep_staging:
        for key in (sidecar_key, tar_key):
            store.client.delete_object(Bucket=common.BUCKET, Key=key)
        print(f"Removed {STAGING_PREFIX}/{args.source}/")
    return 0


def main(argv=None):
    args = build_parser().parse_args(argv)
    try:
        return build(args) if args.command == "build" else publish(args)
    except ReleaseError as error:
        print(f"macos-local-release: {error}", file=sys.stderr)
        return 1
    except subprocess.CalledProcessError as error:
        # The command line of every subprocess here is free of secrets except
        # `security unlock-keychain`, which is reported above without its arguments.
        print(f"macos-local-release: {Path(str(error.cmd[0])).name} failed (exit {error.returncode})",
              file=sys.stderr)
        return 1
    except Exception as error:  # boto3/botocore errors: their messages carry no secret.
        print(f"macos-local-release: {type(error).__name__}: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
