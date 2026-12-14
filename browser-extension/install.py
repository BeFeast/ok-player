#!/usr/bin/env python3
"""Install, update or remove the per-user OK Player Chromium native-messaging bridge."""

from __future__ import annotations

import argparse
import base64
from dataclasses import dataclass, replace
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import stat
import sys
import tempfile

HOST_NAME = "org.ok_player.browser"
STATE_VERSION = 1
MAX_BACKUP_BYTES = 1024 * 1024
EXTENSION_FILES = (
    "bridge.mjs",
    "background.js",
    "error.html",
    "error.js",
    "icons/icon-16.png",
    "icons/icon-32.png",
    "icons/icon-48.png",
    "icons/icon-128.png",
    "manifest.json",  # Publish references only after the new assets are in place.
)
MACOS_SUPPORT = Path("Library/Application Support")
# Per platform: each browser's configuration root under the user's home.
BROWSER_CONFIG_DEFAULTS = {
    "linux": {
        "helium": Path(".config/net.imput.helium"),
        "chromium": Path(".config/chromium"),
        "chrome": Path(".config/google-chrome"),
    },
    "macos": {
        "helium": MACOS_SUPPORT / "net.imput.helium",
        "chromium": MACOS_SUPPORT / "Chromium",
        "chrome": MACOS_SUPPORT / "Google/Chrome",
    },
}
BROWSERS = sorted({name for browsers in BROWSER_CONFIG_DEFAULTS.values() for name in browsers})
MACOS_APP_NAME = "OK Player.app"
MACOS_OPENER = "/usr/bin/open"
OK_PLAYER_SCHEME = "ok-player"


class InstallError(Exception):
    pass


@dataclass(frozen=True)
class Target:
    path: Path
    content: bytes
    mode: int
    kind: str = "file"
    managed_line: str | None = None


def require_absolute(value: str, option: str) -> Path:
    path = Path(value)
    if not path.is_absolute():
        raise InstallError(f"{option} must be an absolute path: {value}")
    return path


def sha256(content: bytes) -> str:
    return hashlib.sha256(content).hexdigest()


def extension_id(manifest: dict[str, object]) -> str:
    key = manifest.get("key")
    if not isinstance(key, str):
        raise InstallError("The extension manifest has no stable public key.")
    try:
        digest = hashlib.sha256(base64.b64decode(key, validate=True)).hexdigest()[:32]
    except (ValueError, TypeError) as error:
        raise InstallError("The extension manifest public key is invalid.") from error
    return "".join(chr(ord("a") + int(nibble, 16)) for nibble in digest)


def json_bytes(value: object) -> bytes:
    return (json.dumps(value, indent=2, ensure_ascii=False) + "\n").encode("utf-8")


def read_small_regular_file(path: Path) -> tuple[bytes, int] | None:
    if path.is_symlink():
        raise InstallError(f"Refusing to replace symbolic link: {path}")
    if not path.exists():
        return None
    if not path.is_file():
        raise InstallError(f"Refusing to replace non-file path: {path}")
    size = path.stat().st_size
    if size > MAX_BACKUP_BYTES:
        raise InstallError(f"Refusing to back up file larger than {MAX_BACKUP_BYTES} bytes: {path}")
    return path.read_bytes(), stat.S_IMODE(path.stat().st_mode)


def stage_file(path: Path, content: bytes, mode: int, *, sync: bool = False) -> Path:
    """Write the content next to `path`, ready to be renamed over it."""
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary_name: str | None = None
    try:
        with tempfile.NamedTemporaryFile(
            dir=path.parent, prefix=f".{path.name}.", delete=False
        ) as stream:
            temporary_name = stream.name
            stream.write(content)
            stream.flush()
            if sync:
                os.fsync(stream.fileno())
        os.chmod(temporary_name, mode)
    except BaseException:
        if temporary_name is not None:
            Path(temporary_name).unlink(missing_ok=True)
        raise
    return Path(temporary_name)


def atomic_write(path: Path, content: bytes, mode: int, *, sync: bool = False) -> None:
    temporary = stage_file(path, content, mode, sync=sync)
    try:
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def append_flag(existing: bytes, flag: str) -> bytes:
    try:
        text = existing.decode("utf-8")
    except UnicodeDecodeError as error:
        raise InstallError("The Helium flags file is not valid UTF-8.") from error
    if any(line.rstrip("\r\n") == flag for line in text.splitlines(keepends=True)):
        return existing
    separator = "" if not text or text.endswith(("\n", "\r")) else "\n"
    return f"{text}{separator}{flag}\n".encode("utf-8")


def remove_one_flag(content: bytes, flag: str) -> bytes:
    try:
        lines = content.decode("utf-8").splitlines(keepends=True)
    except UnicodeDecodeError as error:
        raise InstallError("The Helium flags file is no longer valid UTF-8.") from error
    for index, line in enumerate(lines):
        if line.rstrip("\r\n") == flag:
            del lines[index]
            break
    return "".join(lines).encode("utf-8")


def source_root() -> Path:
    return Path(__file__).resolve().parent


def current_platform() -> str:
    return "macos" if sys.platform == "darwin" else "linux"


@dataclass(frozen=True)
class Layout:
    extension: Path
    host: Path
    state: Path


def layout(args, user_home: Path) -> Layout:
    """Where the installed files and the install record live: the XDG
    directories on Linux, Application Support on macOS."""
    if args.platform == "macos":
        base = user_home / MACOS_SUPPORT / "OK Player/browser-extension"
        return Layout(
            base / args.browser / "extension",
            base / args.browser / "host",
            base / "state" / f"{args.browser}.json",
        )
    return Layout(
        user_home / ".local/share/ok-player/browser-extension" / args.browser / "extension",
        user_home / ".local/lib/ok-player/browser-extension" / args.browser,
        user_home / ".local/state/ok-player/browser-extension" / f"{args.browser}.json",
    )


def browser_config_path(args, user_home: Path) -> Path:
    if args.browser_config_dir:
        return require_absolute(args.browser_config_dir, "--browser-config-dir")
    defaults = BROWSER_CONFIG_DEFAULTS[args.platform]
    if args.browser not in defaults:
        raise InstallError(f"{args.browser} is not supported on {args.platform}.")
    return user_home / defaults[args.browser]


def linux_player(args, user_home: Path) -> Path:
    player = (
        require_absolute(args.player, "--player")
        if args.player
        else user_home / ".local/bin/ok-player"
    )
    if not player.is_file():
        raise InstallError(
            f"OK Player was not found at {player}. Pass --player with its absolute installed path."
        )
    if not os.access(player, os.X_OK):
        raise InstallError(
            f"OK Player is not executable at {player}. Fix its permissions or choose another --player path."
        )
    return player


def macos_app(args, user_home: Path) -> Path:
    """The installed OK Player.app: `--player`, else the per-user then the
    system Applications folder. It must declare the `ok-player` URL scheme,
    because the native host hands it every request as an `ok-player://` link."""
    if args.player:
        app = require_absolute(args.player, "--player")
    else:
        candidates = [user_home / "Applications" / MACOS_APP_NAME, Path("/Applications") / MACOS_APP_NAME]
        app = next((path for path in candidates if path.is_dir()), candidates[0])
    info = app / "Contents/Info.plist"
    if app.suffix != ".app" or not info.is_file():
        raise InstallError(
            f"OK Player.app was not found at {app}. Pass --player with the absolute path of the installed app."
        )
    try:
        plist = plistlib.loads(info.read_bytes())
    except (OSError, plistlib.InvalidFileException, ValueError) as error:
        raise InstallError(f"The app's Info.plist could not be read: {info}") from error
    schemes = {
        scheme.lower()
        for entry in (plist.get("CFBundleURLTypes") or [] if isinstance(plist, dict) else [])
        if isinstance(entry, dict)
        for scheme in entry.get("CFBundleURLSchemes") or []
        if isinstance(scheme, str)
    }
    if OK_PLAYER_SCHEME not in schemes:
        raise InstallError(
            f"The app at {app} does not register ok-player:// links. Install a current OK Player build."
        )
    return app


def packaged_files(paths: Layout) -> tuple[list[Target], dict]:
    root = source_root()
    extension_source = root / "extension"
    host_source = root / "host/ok_player_browser_host.py"
    targets = []
    try:
        targets.append(Target(paths.host / host_source.name, host_source.read_bytes(), 0o755))
        for name in EXTENSION_FILES:
            targets.append(Target(paths.extension / name, (extension_source / name).read_bytes(), 0o644))
    except OSError as error:
        raise InstallError(f"Cannot read bundled browser integration: {error}") from error
    try:
        manifest = json.loads(targets[-1].content)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise InstallError("The bundled extension manifest could not be read.") from error
    if not isinstance(manifest, dict):
        raise InstallError("The bundled extension manifest is invalid.")
    return targets, manifest


def host_config_target(args, user_home: Path, paths: Layout) -> tuple[Target, Path]:
    if args.platform == "macos":
        player = macos_app(args, user_home)
        host_config = {"player_app": os.fspath(player), "opener": MACOS_OPENER}
    else:
        player = linux_player(args, user_home)
        host_config = {"player_path": os.fspath(player)}
    return Target(paths.host / "host-config.json", json_bytes(host_config), 0o600), player


def native_manifest_target(args, user_home: Path, paths: Layout, public_id: str) -> Target:
    native_manifest = {
        "name": HOST_NAME,
        "description": "Open URLs in the installed OK Player",
        "path": os.fspath(paths.host / "ok_player_browser_host.py"),
        "type": "stdio",
        "allowed_origins": [f"chrome-extension://{public_id}/"],
    }
    native_target = (
        browser_config_path(args, user_home)
        / "NativeMessagingHosts"
        / f"{HOST_NAME}.json"
    )
    return Target(native_target, json_bytes(native_manifest), 0o644)


def flag_target(args, user_home: Path, paths: Layout) -> Target | None:
    """The Helium flags file with the extension's line added, if it is missing."""
    if not args.load_extension:
        return None
    if args.browser != "helium" or args.platform != "linux":
        raise InstallError("--load-extension is supported only for the Helium Linux wrapper.")
    flags_path = (
        require_absolute(args.browser_flags_file, "--browser-flags-file")
        if args.browser_flags_file
        else user_home / ".config/helium-browser-flags.conf"
    )
    prior = read_small_regular_file(flags_path)
    prior_content, prior_mode = prior if prior is not None else (b"", 0o644)
    flag = f"--load-extension={paths.extension}"
    updated = append_flag(prior_content, flag)
    if updated == prior_content:
        return None
    return Target(flags_path, updated, prior_mode, "flag", flag)


def record_targets(targets: list[Target]) -> list[dict[str, object]]:
    records: list[dict[str, object]] = []
    seen: set[Path] = set()
    for target in targets:
        if target.path in seen:
            raise InstallError(f"Install plan contains a duplicate target: {target.path}")
        seen.add(target.path)
        prior = read_small_regular_file(target.path)
        prior_content, prior_mode = prior if prior is not None else (None, None)
        records.append(
            {
                "path": os.fspath(target.path),
                "previous": (
                    base64.b64encode(prior_content).decode("ascii")
                    if prior_content is not None
                    else None
                ),
                "previous_mode": prior_mode,
                "installed_sha256": sha256(target.content),
                "kind": target.kind,
                "managed_line": target.managed_line,
            }
        )
    return records


def decode_previous(record: dict[str, object]) -> bytes | None:
    encoded = record.get("previous")
    if encoded is None:
        return None
    if not isinstance(encoded, str):
        raise InstallError("The install state contains an invalid backup.")
    try:
        return base64.b64decode(encoded, validate=True)
    except (ValueError, TypeError) as error:
        raise InstallError("The install state contains an invalid backup.") from error


def restore_target(record: dict[str, object]) -> None:
    raw_path = record.get("path")
    installed_hash = record.get("installed_sha256")
    if not isinstance(raw_path, str) or not Path(raw_path).is_absolute():
        raise InstallError("The install state contains an invalid target path.")
    if not isinstance(installed_hash, str) or len(installed_hash) != 64:
        raise InstallError("The install state contains an invalid installed checksum.")
    path = Path(raw_path)
    prior = decode_previous(record)
    prior_mode = record.get("previous_mode")
    if prior is not None and not isinstance(prior_mode, int):
        raise InstallError("The install state contains an invalid prior file mode.")
    current = read_small_regular_file(path)
    if current is None:
        if prior is not None:
            atomic_write(path, prior, prior_mode)
        return

    current_content, current_mode = current
    current_hash = sha256(current_content)
    if current_hash == installed_hash:
        if prior is None:
            path.unlink()
        else:
            atomic_write(path, prior, prior_mode)
        return
    if prior is not None and current_hash == sha256(prior):
        return

    if record.get("kind") == "flag":
        managed_line = record.get("managed_line")
        if not isinstance(managed_line, str):
            raise InstallError("The install state contains an invalid managed flag.")
        updated = remove_one_flag(current_content, managed_line)
        if updated != current_content:
            atomic_write(path, updated, current_mode)
        return

    raise InstallError(
        f"Refusing to overwrite a file changed after installation: {path}. Preserve or move it, then retry uninstall."
    )


def install(args, user_home: Path, dry_run: bool) -> int:
    paths = layout(args, user_home)
    state = paths.state
    if state.is_symlink():
        raise InstallError(f"Refusing symbolic-link install state: {state}")
    if state.exists():
        return update(args, user_home, paths, dry_run)
    flag = flag_target(args, user_home, paths)
    targets, manifest = packaged_files(paths)
    public_id = extension_id(manifest)
    config, player = host_config_target(args, user_home, paths)
    targets += [config, native_manifest_target(args, user_home, paths, public_id)]
    if flag is not None:
        targets.append(flag)
    records = record_targets(targets)
    verb = "Would install" if dry_run else "Installing"
    print(f"{verb} extension {public_id} for {args.browser} with player {player}")
    for target in targets:
        print(f"  {target.path}")
    if dry_run:
        print("Dry run only; no files were changed and no browser was started.")
        return 0

    state_document = {
        "version": STATE_VERSION,
        "browser": args.browser,
        "extension_id": public_id,
        "extension_version": manifest.get("version"),
        "targets": records,
    }
    atomic_write(state, json_bytes(state_document), 0o600, sync=True)
    try:
        for target in targets:
            atomic_write(target.path, target.content, target.mode)
    except Exception as error:
        rollback_failed = False
        for record in reversed(records):
            try:
                restore_target(record)
            except (InstallError, OSError):
                rollback_failed = True
        if rollback_failed:
            raise InstallError(
                f"Installation failed and automatic rollback was incomplete. Run --rollback using the state at {state}."
            ) from error
        state.unlink(missing_ok=True)
        raise InstallError(f"Installation failed: {error}") from error
    print("Installed files; no browser was started.")
    if not args.load_extension:
        print(
            "To add the extension: open chrome://extensions, turn on Developer mode, "
            f"choose Load unpacked and select {paths.extension}"
        )
    else:
        print("Restart Helium to load the extension.")
    return 0


def load_state(paths: Layout, browser: str) -> dict:
    state = paths.state
    if state.is_symlink() or not state.is_file():
        raise InstallError(f"No recorded {browser} browser integration was found at {state}.")
    try:
        document = json.loads(state.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise InstallError(f"The install state is unreadable: {state}") from error
    if (
        not isinstance(document, dict)
        or document.get("version") != STATE_VERSION
        or document.get("browser") != browser
        or not isinstance(document.get("targets"), list)
        or not isinstance(document.get("pending_update", []), list)
        or not all(
            isinstance(record, dict) and isinstance(record.get("path"), str)
            for record in document["targets"] + document.get("pending_update", [])
        )
    ):
        raise InstallError(f"The install state is invalid: {state}")
    return document


def recover_update(paths: Layout, document: dict) -> dict:
    """Put back the files of an update that did not finish, whether it failed or
    the installer was killed between two writes. Returns the state without it."""
    errors = []
    for snapshot in reversed(document.get("pending_update", [])):
        try:
            restore_target(snapshot)
        except (OSError, InstallError) as error:
            errors.append(str(error))
    if errors:
        raise InstallError("An unfinished update could not be undone: " + " ".join(errors))
    recovered = {key: value for key, value in document.items() if key != "pending_update"}
    atomic_write(paths.state, json_bytes(recovered), 0o600, sync=True)
    return recovered


def version_key(version: object) -> tuple[int, ...] | None:
    if not isinstance(version, str) or not re.fullmatch(r"[0-9]+(\.[0-9]+)*", version):
        return None
    parts = [int(part) for part in version.split(".")]
    while parts and parts[-1] == 0:
        parts.pop()
    return tuple(parts)


def installed_version(paths: Layout, document: dict) -> object:
    """Installs made before the version was recorded have it only in the manifest."""
    if "extension_version" in document:
        return document["extension_version"]
    current = read_small_regular_file(paths.extension / "manifest.json")
    try:
        manifest = json.loads(current[0]) if current is not None else None
    except (UnicodeDecodeError, json.JSONDecodeError):
        return None
    return manifest.get("version") if isinstance(manifest, dict) else None


def update_targets(
    args, user_home: Path, paths: Layout, records: dict[str, dict], packaged: list[Target], public_id: str
) -> list[Target]:
    """What this package would install over the recorded one. The player and the
    browser stay the recorded ones unless the command names another player."""
    flag = flag_target(args, user_home, paths)
    targets = list(packaged)

    config = paths.host / "host-config.json"
    current = read_small_regular_file(config)
    record = records.get(os.fspath(config))
    if args.player or record is None or current is None or current[0] == decode_previous(record):
        targets.append(host_config_target(args, user_home, paths)[0])

    recorded = [
        Path(path)
        for path in records
        if Path(path).name == f"{HOST_NAME}.json" and Path(path).parent.name == "NativeMessagingHosts"
    ]
    native = native_manifest_target(args, user_home, paths, public_id)
    if recorded:
        if args.browser_config_dir and native.path != recorded[0]:
            raise InstallError(
                f"This installation is registered in {recorded[0].parent}. "
                "Run --uninstall before moving it to another browser configuration."
            )
        native = replace(native, path=recorded[0])
    targets.append(native)
    if flag is not None:
        targets.append(flag)
    return targets


def update(args, user_home: Path, paths: Layout, dry_run: bool) -> int:
    document = load_state(paths, args.browser)
    if "pending_update" in document:
        if dry_run:
            print("An earlier update did not finish. --apply will undo it and then update.")
            print("Dry run only; no files were changed and no browser was started.")
            return 0
        document = recover_update(paths, document)
        print("Undid an earlier update that did not finish.")

    packaged, manifest = packaged_files(paths)
    public_id = extension_id(manifest)
    version = manifest.get("version")
    if version_key(version) is None:
        raise InstallError("The bundled extension manifest has no valid version.")
    if document.get("extension_id") != public_id:
        raise InstallError("The bundled extension ID does not match this installation.")
    records = {record["path"]: dict(record) for record in document["targets"]}
    if os.fspath(paths.extension / "manifest.json") not in records:
        raise InstallError(
            "This installation was recorded under another home path. "
            f"Use the --user-home it was installed with; see {paths.state}."
        )

    old_version = installed_version(paths, document)
    old_key = version_key(old_version)
    if old_key is not None and old_key > version_key(version):
        print(
            f"The installed extension {old_version} for {args.browser} is newer than "
            f"this package ({version}). Nothing was changed."
        )
        return 0

    # `installed_sha256` is what the last run wrote, so comparing it with the
    # file and the package tells an edit by the user from a new version.
    changes: list[tuple[Target, dict]] = []
    kept: list[Path] = []
    conflicts: list[Path] = []
    adopted = False
    targets = update_targets(args, user_home, paths, records, packaged, public_id)
    for target, snapshot in zip(targets, record_targets(targets)):
        record = records.get(snapshot["path"])
        if record is None:
            # Not ours yet: a file already there is backed up for uninstall.
            records[snapshot["path"]] = snapshot
            changes.append((target, snapshot))
            continue
        if target.kind == "flag":
            # Keep the first record: uninstall then removes only our line.
            changes.append((target, snapshot))
            continue
        current = decode_previous(snapshot)
        base, new = record.get("installed_sha256"), snapshot["installed_sha256"]
        if current == target.content:
            adopted = adopted or base != new
        elif current is None or sha256(current) == base or current == decode_previous(record):
            changes.append((target, snapshot))
        elif base == new:
            kept.append(target.path)
            continue
        else:
            conflicts.append(target.path)
            continue
        record["installed_sha256"] = new
    if conflicts:
        raise InstallError(
            "Nothing was updated. The new version replaces files that were changed after installation: "
            + ", ".join(map(str, conflicts))
            + ". Move your copies elsewhere, then run the same command again."
        )

    for path in kept:
        print(f"Kept your changed file: {path}")
    if not changes:
        if adopted and not dry_run:
            updated = dict(document, extension_version=version, targets=list(records.values()))
            atomic_write(paths.state, json_bytes(updated), 0o600, sync=True)
        print(f"Open in OK Player {version} for {args.browser} is already up to date. Nothing was changed.")
        return 0
    verb = "Would update" if dry_run else "Updating"
    print(f"{verb} extension {public_id} for {args.browser} from {old_version or 'an unknown version'} to {version}")
    for target, _ in changes:
        print(f"  {target.path}")
    if dry_run:
        print("Dry run only; no files were changed and no browser was started.")
        return 0

    updated = dict(document, extension_version=version, targets=list(records.values()))
    write_update(paths, document, updated, changes)
    print("Updated in place; no browser was started.")
    if any(paths.extension in target.path.parents for target, _ in changes):
        print("In each browser profile, open chrome://extensions and click Reload on Open in OK Player.")
    return 0


def write_update(paths: Layout, document: dict, updated: dict, changes: list[tuple[Target, dict]]) -> None:
    """Replace the files as one step: write every new file beside the old one
    first, record how to undo, rename, then commit the new state."""
    staged: list[tuple[Path, Path]] = []
    pending = dict(document, pending_update=[snapshot for _, snapshot in changes])
    recording = False
    try:
        for target, _ in changes:
            staged.append((stage_file(target.path, target.content, target.mode), target.path))
        recording = True
        atomic_write(paths.state, json_bytes(pending), 0o600, sync=True)
        for temporary, path in staged:
            os.replace(temporary, path)
        atomic_write(paths.state, json_bytes(updated), 0o600, sync=True)
    except BaseException as error:
        if recording:
            try:
                recover_update(paths, pending)
            except (InstallError, OSError) as recovery:
                raise InstallError(
                    f"Update failed: {error}. {recovery} Run the same command again to finish the recovery."
                ) from error
        if isinstance(error, OSError):
            raise InstallError(f"Update failed; the previous installation is unchanged: {error}") from error
        raise
    finally:
        for temporary, _ in staged:
            temporary.unlink(missing_ok=True)


def uninstall(args, user_home: Path) -> int:
    paths = layout(args, user_home)
    state = paths.state
    document = load_state(paths, args.browser)
    if "pending_update" in document:
        document = recover_update(paths, document)

    records = document["targets"]
    # Detect conflicts before removing any ordinary managed file.
    for record in records:
        if not isinstance(record, dict):
            raise InstallError("The install state contains an invalid target record.")
        if record.get("kind") == "flag":
            continue
        raw_path = record.get("path")
        installed_hash = record.get("installed_sha256")
        if (
            not isinstance(raw_path, str)
            or not Path(raw_path).is_absolute()
            or not isinstance(installed_hash, str)
        ):
            raise InstallError("The install state contains an invalid target record.")
        current = read_small_regular_file(Path(raw_path))
        prior = decode_previous(record)
        if current is None:
            continue
        current_hash = sha256(current[0])
        if current_hash == installed_hash or (prior is not None and current_hash == sha256(prior)):
            continue
        raise InstallError(
            f"Refusing to overwrite a file changed after installation: {raw_path}. Preserve or move it, then retry uninstall."
        )

    for record in reversed(records):
        restore_target(record)
    state.unlink()
    print(f"Removed the recorded {args.browser} browser integration; unrelated files and flags were preserved.")
    return 0


def parser() -> argparse.ArgumentParser:
    result = argparse.ArgumentParser(
        description="Install the per-user OK Player browser extension and native host."
    )
    result.add_argument(
        "--user-home", required=True, help="Absolute home directory of the target user"
    )
    result.add_argument("--browser", required=True, choices=BROWSERS)
    result.add_argument(
        "--platform",
        choices=sorted(BROWSER_CONFIG_DEFAULTS),
        default=current_platform(),
        help="Target platform; defaults to the one the installer runs on",
    )
    result.add_argument(
        "--browser-config-dir",
        help="Absolute browser profile configuration root; defaults from --user-home and --browser",
    )
    result.add_argument(
        "--browser-flags-file",
        help="Absolute Helium wrapper flags file; defaults to USER_HOME/.config/helium-browser-flags.conf",
    )
    result.add_argument(
        "--player",
        help=(
            "Absolute installed OK Player: on Linux the launcher (default USER_HOME/.local/bin/ok-player), "
            "on macOS OK Player.app (default USER_HOME/Applications, then /Applications)"
        ),
    )
    result.add_argument(
        "--load-extension",
        action="store_true",
        help="Add the unpacked extension path to the Helium wrapper flags for its next launch",
    )
    actions = result.add_mutually_exclusive_group(required=True)
    actions.add_argument("--dry-run", action="store_true", help="Print the plan without changing files")
    actions.add_argument("--apply", action="store_true", help="Install the integration, or update an existing one in place")
    actions.add_argument("--rollback", action="store_true", help="Restore the files from before the first install")
    actions.add_argument("--uninstall", action="store_true", help="Alias for --rollback")
    return result


def main(argv: list[str] | None = None) -> int:
    args = parser().parse_args(argv)
    try:
        user_home = require_absolute(args.user_home, "--user-home")
        if args.rollback or args.uninstall:
            return uninstall(args, user_home)
        return install(args, user_home, args.dry_run)
    except (InstallError, OSError) as error:
        parser().error(str(error))
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
