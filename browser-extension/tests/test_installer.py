from __future__ import annotations

import base64
import hashlib
import json
import os
from pathlib import Path
import plistlib
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
HOST_NAME = "org.ok_player.browser"
INSTALLER_TIMEOUT_SECONDS = 30


class InstallerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory()
        self.home = Path(self.temporary.name) / "user-home"
        self.home.mkdir()
        self.player = self.home / ".local/bin/ok-player"
        self.player.parent.mkdir(parents=True)
        self.player.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        self.player.chmod(0o755)

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def run_installer(self, *arguments: str, expect_success: bool = True, package: Path = ROOT):
        if "--platform" not in arguments:
            arguments = ("--platform", "linux", *arguments)
        command = [
            sys.executable,
            os.fspath(package / "install.py"),
            "--user-home",
            os.fspath(self.home),
            *arguments,
        ]
        try:
            completed = subprocess.run(
                command,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                check=False,
                timeout=INSTALLER_TIMEOUT_SECONDS,
            )
        except subprocess.TimeoutExpired as error:
            stdout = (
                error.stdout
                if isinstance(error.stdout, str)
                else (error.stdout or b"").decode("utf-8", errors="replace")
            )
            stderr = (
                error.stderr
                if isinstance(error.stderr, str)
                else (error.stderr or b"").decode("utf-8", errors="replace")
            )
            self.fail(
                f"installer timed out after {error.timeout}s: {command!r}\n"
                f"stdout:\n{stdout}\n"
                f"stderr:\n{stderr}"
            )
        if expect_success and completed.returncode != 0:
            self.fail(f"installer failed: {completed.stderr}")
        return completed

    def test_dry_run_reports_absolute_targets_without_writing(self) -> None:
        config = self.home / "custom-helium"
        completed = self.run_installer(
            "--browser",
            "helium",
            "--browser-config-dir",
            os.fspath(config),
            "--player",
            os.fspath(self.player),
            "--dry-run",
        )
        self.assertIn("Dry run only", completed.stdout)
        self.assertIn(os.fspath(config / "NativeMessagingHosts"), completed.stdout)
        self.assertFalse(config.exists())
        self.assertFalse(
            (self.home / ".local/state/ok-player/browser-extension/helium.json").exists()
        )

    def test_apply_installs_fixed_origin_and_uninstall_restores_files_and_flags(self) -> None:
        config = self.home / "custom-helium"
        native_manifest = config / "NativeMessagingHosts" / f"{HOST_NAME}.json"
        native_manifest.parent.mkdir(parents=True)
        prior_manifest = b'{"name":"preexisting-host"}\n'
        native_manifest.write_bytes(prior_manifest)
        flags = self.home / ".config/helium-browser-flags.conf"
        flags.parent.mkdir(parents=True)
        original_flags = "--enable-features=UseOzonePlatform\n# operator setting\n"
        flags.write_text(original_flags, encoding="utf-8")

        applied = self.run_installer(
            "--browser",
            "helium",
            "--browser-config-dir",
            os.fspath(config),
            "--player",
            os.fspath(self.player),
            "--load-extension",
            "--apply",
        )
        self.assertIn("no browser was started", applied.stdout)

        extension_dir = (
            self.home / ".local/share/ok-player/browser-extension/helium/extension"
        )
        manifest = json.loads((extension_dir / "manifest.json").read_text(encoding="utf-8"))
        digest = hashlib.sha256(base64.b64decode(manifest["key"])).hexdigest()[:32]
        expected_id = "".join(chr(ord("a") + int(nibble, 16)) for nibble in digest)
        installed_native = json.loads(native_manifest.read_text(encoding="utf-8"))
        self.assertEqual(
            installed_native["allowed_origins"], [f"chrome-extension://{expected_id}/"]
        )
        self.assertTrue(Path(installed_native["path"]).is_absolute())
        host_config = Path(installed_native["path"]).with_name("host-config.json")
        self.assertEqual(
            json.loads(host_config.read_text(encoding="utf-8"))["player_path"],
            os.fspath(self.player),
        )
        self.assertTrue(os.access(installed_native["path"], os.X_OK))
        managed_flag = f"--load-extension={extension_dir}"
        self.assertEqual(flags.read_text(encoding="utf-8"), original_flags + managed_flag + "\n")

        with flags.open("a", encoding="utf-8") as stream:
            stream.write("--operator-added-later\n")
        removed = self.run_installer("--browser", "helium", "--uninstall")
        self.assertIn("unrelated files and flags were preserved", removed.stdout)
        self.assertEqual(native_manifest.read_bytes(), prior_manifest)
        self.assertEqual(
            flags.read_text(encoding="utf-8"), original_flags + "--operator-added-later\n"
        )
        self.assertFalse((extension_dir / "manifest.json").exists())
        self.assertFalse(
            (self.home / ".local/state/ok-player/browser-extension/helium.json").exists()
        )

    def test_rollback_alias_restores_a_preexisting_chromium_manifest(self) -> None:
        config = self.home / ".config/chromium"
        native_manifest = config / "NativeMessagingHosts" / f"{HOST_NAME}.json"
        native_manifest.parent.mkdir(parents=True)
        native_manifest.write_text("preexisting\n", encoding="utf-8")

        self.run_installer(
            "--browser",
            "chromium",
            "--player",
            os.fspath(self.player),
            "--apply",
        )
        self.assertNotEqual(native_manifest.read_text(encoding="utf-8"), "preexisting\n")
        self.run_installer("--browser", "chromium", "--rollback")
        self.assertEqual(native_manifest.read_text(encoding="utf-8"), "preexisting\n")

    def test_apply_rejects_a_missing_player_without_installing_anything(self) -> None:
        missing = self.home / ".local/bin/missing-player"
        completed = self.run_installer(
            "--browser",
            "chromium",
            "--player",
            os.fspath(missing),
            "--apply",
            expect_success=False,
        )
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("Pass --player", completed.stderr)
        self.assertFalse((self.home / ".config/chromium").exists())
        self.assertFalse(
            (self.home / ".local/state/ok-player/browser-extension/chromium.json").exists()
        )

    def test_uninstall_refuses_to_overwrite_a_managed_file_changed_later(self) -> None:
        self.run_installer(
            "--browser",
            "chromium",
            "--player",
            os.fspath(self.player),
            "--apply",
        )
        background = (
            self.home
            / ".local/share/ok-player/browser-extension/chromium/extension/background.js"
        )
        background.write_text("operator replacement\n", encoding="utf-8")

        completed = self.run_installer(
            "--browser", "chromium", "--uninstall", expect_success=False
        )
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("changed after installation", completed.stderr)
        self.assertEqual(background.read_text(encoding="utf-8"), "operator replacement\n")
        self.assertTrue(
            (self.home / ".local/state/ok-player/browser-extension/chromium.json").exists()
        )

    def make_app(self, schemes: list[str]) -> Path:
        app = self.home / "Applications/OK Player.app"
        (app / "Contents").mkdir(parents=True)
        plist = {
            "CFBundleIdentifier": "uk.oklabs.ok-player",
            "CFBundleURLTypes": [{"CFBundleURLName": "uk.oklabs.ok-player", "CFBundleURLSchemes": schemes}],
        }
        (app / "Contents/Info.plist").write_bytes(plistlib.dumps(plist))
        return app

    MAC_CHROME = ("--platform", "macos", "--browser", "chrome")
    LINUX_CHROME = ("--platform", "linux", "--browser", "chrome")

    def paths(self, *, macos: bool) -> dict[str, Path]:
        if macos:
            support = self.home / "Library/Application Support"
            base = support / "OK Player/browser-extension"
            extension, host = base / "chrome/extension", base / "chrome/host"
            state, config = base / "state/chrome.json", support / "Google/Chrome"
        else:
            local = self.home / ".local"
            extension = local / "share/ok-player/browser-extension/chrome/extension"
            host = local / "lib/ok-player/browser-extension/chrome"
            state = local / "state/ok-player/browser-extension/chrome.json"
            config = self.home / ".config/google-chrome"
        return {
            "extension": extension,
            "manifest": extension / "manifest.json",
            "background": extension / "background.js",
            "bridge": extension / "bridge.mjs",
            "host": host / "ok_player_browser_host.py",
            "config": host / "host-config.json",
            "state": state,
            "native": config / "NativeMessagingHosts" / f"{HOST_NAME}.json",
        }

    def make_package(self, version: str, *, change: tuple[str, ...] = ()) -> Path:
        """A copy of the package as another release would ship it."""
        package = Path(self.temporary.name) / f"package-{version}"
        shutil.copytree(ROOT, package, ignore=shutil.ignore_patterns("tests", "__pycache__"))
        manifest = package / "extension/manifest.json"
        document = json.loads(manifest.read_bytes())
        document["version"] = version
        manifest.write_text(json.dumps(document), encoding="utf-8")
        for name in change:
            with (package / name).open("a", encoding="utf-8") as stream:
                stream.write(f"\n# release {version}\n")
        return package

    def snapshot(self) -> dict[str, tuple[bytes, int]]:
        """Every file under the temporary home, with its mode."""
        return {
            os.fspath(path.relative_to(self.home)): (path.read_bytes(), path.stat().st_mode)
            for path in self.home.rglob("*")
            if path.is_file()
        }

    def install_before_icons(self) -> dict[str, Path]:
        """An install as the releases before the icon left it: no icon files and
        no version in the record, and a user's file backed up at first install."""
        self.make_app(["ok-player"])
        paths = self.paths(macos=True)
        manifest, state = paths["manifest"], paths["state"]
        manifest.parent.mkdir(parents=True)
        manifest.write_bytes(b"prior contents")
        self.run_installer(*self.MAC_CHROME, "--apply")
        old = json.loads(manifest.read_bytes())
        old["version"] = "1.0.0"
        del old["icons"], old["action"]["default_icon"]
        manifest.write_text(json.dumps(old), encoding="utf-8")
        icons = paths["extension"] / "icons"
        shutil.rmtree(icons)
        record = json.loads(state.read_bytes())
        del record["extension_version"]
        record["targets"] = [item for item in record["targets"] if Path(item["path"]).parent != icons]
        for item in record["targets"]:
            if Path(item["path"]) == manifest:
                item["installed_sha256"] = hashlib.sha256(manifest.read_bytes()).hexdigest()
        state.write_text(json.dumps(record), encoding="utf-8")
        return paths

    def test_second_apply_adds_the_icons_to_an_install_made_before_them(self) -> None:
        paths = self.install_before_icons()
        extension_id = json.loads(paths["state"].read_bytes())["extension_id"]

        updated = self.run_installer(*self.MAC_CHROME, "--apply")
        self.assertIn("click Reload", updated.stdout)
        self.assertEqual(json.loads(paths["state"].read_bytes())["extension_id"], extension_id)
        manifest = json.loads(paths["manifest"].read_bytes())
        self.assertNotEqual(manifest["version"], "1.0.0")
        self.assertEqual(set(manifest["icons"]), {"16", "32", "48", "128"})
        self.assertEqual(set(manifest["action"]["default_icon"]), {"16", "32"})
        for icons in (manifest["icons"], manifest["action"]["default_icon"]):
            for size, relative in icons.items():
                png = (paths["extension"] / relative).read_bytes()
                self.assertEqual(png[:8], b"\x89PNG\r\n\x1a\n")
                self.assertEqual(struct.unpack(">II", png[16:24]), (int(size), int(size)))

        self.run_installer(*self.MAC_CHROME, "--uninstall")
        self.assertEqual(paths["manifest"].read_bytes(), b"prior contents")
        self.assertFalse(list((paths["extension"] / "icons").iterdir()))

    def test_updates_replace_files_and_native_manifest_and_uninstall_restores_the_original(self) -> None:
        self.make_app(["ok-player"])
        for macos, args in ((False, self.LINUX_CHROME), (True, self.MAC_CHROME)):
            with self.subTest(macos=macos):
                paths = self.paths(macos=macos)
                paths["native"].parent.mkdir(parents=True)
                paths["native"].write_bytes(b"the user's own manifest")
                paths["native"].chmod(0o600)
                before = self.snapshot()
                self.run_installer(*args, "--apply")
                identity = json.loads(paths["native"].read_bytes())
                config = paths["config"].read_bytes()

                for version in ("7.0.0", "7.1.0"):
                    package = self.make_package(
                        f"{version}.{int(macos)}",
                        change=("extension/background.js", "host/ok_player_browser_host.py"),
                    )
                    installer = package / "install.py"
                    source = installer.read_text(encoding="utf-8")
                    changed = source.replace("Open URLs in the installed OK Player", f"Host {version}")
                    self.assertNotEqual(source, changed)
                    installer.write_text(changed, encoding="utf-8")
                    self.run_installer(*args, "--apply", package=package)
                    for installed, shipped in (
                        ("manifest", "extension/manifest.json"),
                        ("background", "extension/background.js"),
                        ("host", "host/ok_player_browser_host.py"),
                    ):
                        self.assertEqual(paths[installed].read_bytes(), (package / shipped).read_bytes())
                    self.assertTrue(os.access(paths["host"], os.X_OK))
                    native = json.loads(paths["native"].read_bytes())
                    self.assertEqual(native, {**identity, "description": f"Host {version}"})
                    self.assertEqual(paths["config"].read_bytes(), config)

                self.run_installer(*args, "--uninstall")
                self.assertEqual(self.snapshot(), before)

    def test_apply_on_a_current_or_newer_install_says_so_and_changes_nothing(self) -> None:
        newer = self.make_package("9.10.0", change=("extension/background.js",))
        older = self.make_package("9.9.0")
        self.run_installer(*self.LINUX_CHROME, "--apply", package=newer)
        before = self.snapshot()

        current = self.run_installer(*self.LINUX_CHROME, "--apply", package=newer)
        self.assertIn("already up to date. Nothing was changed", current.stdout)
        self.assertEqual(self.snapshot(), before)

        downgrade = self.run_installer(*self.LINUX_CHROME, "--apply", package=older)
        self.assertIn("9.10.0 for chrome is newer than this package (9.9.0)", downgrade.stdout)
        self.assertEqual(self.snapshot(), before)

    def test_dry_run_over_an_install_shows_the_update_and_writes_nothing(self) -> None:
        self.run_installer(*self.LINUX_CHROME, "--apply")
        before = self.snapshot()
        planned = self.run_installer(
            *self.LINUX_CHROME, "--dry-run", package=self.make_package("9.0.0")
        )
        self.assertIn("Would update", planned.stdout)
        self.assertIn(os.fspath(self.paths(macos=False)["manifest"]), planned.stdout)
        self.assertEqual(self.snapshot(), before)

    def test_update_stops_before_a_file_the_user_changed_and_continues_once_it_is_moved(self) -> None:
        self.run_installer(*self.LINUX_CHROME, "--apply")
        paths = self.paths(macos=False)
        paths["background"].write_bytes(b"local changes")
        package = self.make_package("9.0.0", change=("extension/background.js",))
        before = self.snapshot()

        refused = self.run_installer(
            *self.LINUX_CHROME, "--apply", package=package, expect_success=False
        )
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn(os.fspath(paths["background"]), refused.stderr)
        self.assertEqual(self.snapshot(), before)

        copy = paths["background"].rename(self.home / "my-background.js")
        self.run_installer(*self.LINUX_CHROME, "--apply", package=package)
        self.assertEqual(copy.read_bytes(), b"local changes")
        self.assertEqual(
            paths["background"].read_bytes(), (package / "extension/background.js").read_bytes()
        )

    def test_update_keeps_a_changed_file_the_new_version_does_not_touch(self) -> None:
        self.run_installer(*self.LINUX_CHROME, "--apply")
        paths = self.paths(macos=False)
        native = json.loads(paths["native"].read_bytes())
        native["allowed_origins"].append("chrome-extension://" + "a" * 32 + "/")
        paths["native"].write_text(json.dumps(native), encoding="utf-8")
        edited = paths["native"].read_bytes()

        updated = self.run_installer(
            *self.LINUX_CHROME, "--apply", package=self.make_package("9.0.0")
        )
        self.assertIn(f"Kept your changed file: {paths['native']}", updated.stdout)
        self.assertEqual(paths["native"].read_bytes(), edited)
        self.assertEqual(json.loads(paths["manifest"].read_bytes())["version"], "9.0.0")

    def test_update_backs_up_a_users_file_found_where_a_new_file_goes(self) -> None:
        paths = self.install_before_icons()
        icon = paths["extension"] / "icons/icon-128.png"
        icon.parent.mkdir()
        icon.write_bytes(b"custom icon")
        unrelated = icon.with_name("notes.txt")
        unrelated.write_bytes(b"not ours")

        self.run_installer(*self.MAC_CHROME, "--apply")
        self.assertEqual(icon.read_bytes()[:4], b"\x89PNG")
        self.run_installer(
            *self.MAC_CHROME, "--apply",
            package=self.make_package("9.0.0", change=("extension/icons/icon-128.png",)),
        )
        self.run_installer(*self.MAC_CHROME, "--uninstall")
        self.assertEqual(icon.read_bytes(), b"custom icon")
        self.assertEqual(unrelated.read_bytes(), b"not ours")

    def run_with_failing_replace(self, package: Path, failure: str) -> subprocess.CompletedProcess:
        """Run the package's installer with `failure` executed right after the
        new extension manifest, one of the last files, was put in place."""
        script = f"""
import os, runpy, sys
replace = os.replace
done = False
def failing(source, target):
    global done
    replace(source, target)
    if not done and str(target).endswith("extension/manifest.json"):
        done = True
        {failure}
os.replace = failing
sys.argv = sys.argv[1:]
runpy.run_path(sys.argv[0], run_name="__main__")
"""
        return subprocess.run(
            [
                sys.executable, "-c", script, os.fspath(package / "install.py"),
                "--user-home", os.fspath(self.home), *self.LINUX_CHROME, "--apply",
            ],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=False,
            timeout=INSTALLER_TIMEOUT_SECONDS,
        )

    def test_failed_update_leaves_the_old_install_as_it_was(self) -> None:
        original = self.snapshot()
        self.run_installer(*self.LINUX_CHROME, "--apply")
        package = self.make_package(
            "9.0.0", change=("extension/background.js", "host/ok_player_browser_host.py")
        )
        before = self.snapshot()
        for failure in ("raise OSError('disk failure')", "raise KeyboardInterrupt()"):
            with self.subTest(failure=failure):
                failed = self.run_with_failing_replace(package, failure)
                self.assertNotEqual(failed.returncode, 0)
                after = self.snapshot()
                state = os.fspath(self.paths(macos=False)["state"].relative_to(self.home))
                self.assertEqual(json.loads(after[state][0]), json.loads(before[state][0]))
                self.assertEqual(after, before)
        self.run_installer(*self.LINUX_CHROME, "--uninstall")
        self.assertEqual(self.snapshot(), original)

    def test_killed_update_is_undone_by_the_next_apply_or_uninstall(self) -> None:
        original = self.snapshot()
        paths = self.paths(macos=False)
        for version, action in (("9.0.0", "--apply"), ("9.1.0", "--uninstall")):
            with self.subTest(action=action):
                self.run_installer(*self.LINUX_CHROME, "--apply")
                package = self.make_package(version, change=("extension/bridge.mjs",))
                killed = self.run_with_failing_replace(package, "os._exit(9)")
                self.assertEqual(killed.returncode, 9)
                self.assertEqual(json.loads(paths["manifest"].read_bytes())["version"], version)

                self.run_installer(*self.LINUX_CHROME, action, package=package)
                if action == "--apply":
                    self.assertNotIn("pending_update", json.loads(paths["state"].read_bytes()))
                    self.assertEqual(
                        paths["bridge"].read_bytes(), (package / "extension/bridge.mjs").read_bytes()
                    )
                    self.run_installer(*self.LINUX_CHROME, "--uninstall")
                for path in paths["extension"].rglob("*"):
                    self.assertFalse(path.is_file(), path)
                self.assertFalse(paths["native"].exists())
                self.assertFalse(paths["state"].exists())
                self.assertEqual(self.player.read_bytes(), original[".local/bin/ok-player"][0])

    def test_update_keeps_the_recorded_player_and_browser_until_told_otherwise(self) -> None:
        player = self.player.rename(self.home / "portable player")
        custom = self.home / "custom config"
        args = ("--browser", "helium")
        self.run_installer(
            *args, "--browser-config-dir", os.fspath(custom), "--player", os.fspath(player),
            "--load-extension", "--apply",
        )
        flags = self.home / ".config/helium-browser-flags.conf"
        flags.write_bytes(flags.read_bytes() + b"--operator-added-later\n")
        config = self.home / ".local/lib/ok-player/browser-extension/helium/host-config.json"
        native = custom / "NativeMessagingHosts" / f"{HOST_NAME}.json"
        previous = flags.read_bytes(), config.read_bytes(), native.read_bytes()
        self.run_installer(*args, "--apply", package=self.make_package("9.0.0"))
        self.assertEqual(previous, (flags.read_bytes(), config.read_bytes(), native.read_bytes()))
        self.assertFalse((self.home / ".config/net.imput.helium").exists())

        newer = self.make_package("9.1.0")
        moved = self.run_installer(
            *args, "--browser-config-dir", os.fspath(self.home / "other"), "--apply",
            package=newer, expect_success=False,
        )
        self.assertIn("Run --uninstall before moving it", moved.stderr)
        self.assertFalse((self.home / "other").exists())

        replacement = player.rename(self.home / "new player")
        flags.write_bytes(b"--operator-added-later\n")
        self.run_installer(
            *args, "--player", os.fspath(replacement), "--load-extension", "--apply", package=newer
        )
        self.assertEqual(json.loads(config.read_bytes())["player_path"], os.fspath(replacement))
        self.assertIn(b"--load-extension=", flags.read_bytes())
        self.run_installer(*args, "--uninstall")
        self.assertEqual(flags.read_bytes(), b"--operator-added-later\n")
        self.assertFalse(config.exists())

    def test_macos_chrome_install_binds_the_app_and_uninstall_removes_it(self) -> None:
        app = self.make_app(["ok-player"])
        support = self.home / "Library/Application Support"
        native_manifest = support / "Google/Chrome/NativeMessagingHosts" / f"{HOST_NAME}.json"
        state = support / "OK Player/browser-extension/state/chrome.json"

        applied = self.run_installer("--platform", "macos", "--browser", "chrome", "--apply")
        extension_dir = support / "OK Player/browser-extension/chrome/extension"
        self.assertIn(f"Load unpacked and select {extension_dir}", applied.stdout)
        self.assertTrue((extension_dir / "manifest.json").is_file())
        installed_manifest = json.loads((extension_dir / "manifest.json").read_text(encoding="utf-8"))
        for size, relative in installed_manifest["icons"].items():
            icon = extension_dir / relative
            self.assertEqual(icon.read_bytes()[:8], b"\x89PNG\r\n\x1a\n", f"icon {size} is installed")
        for relative in installed_manifest["action"]["default_icon"].values():
            self.assertTrue((extension_dir / relative).is_file())
        installed_native = json.loads(native_manifest.read_text(encoding="utf-8"))
        host = Path(installed_native["path"])
        self.assertEqual(host.parent, support / "OK Player/browser-extension/chrome/host")
        self.assertTrue(os.access(host, os.X_OK))
        self.assertEqual(
            json.loads(host.with_name("host-config.json").read_text(encoding="utf-8")),
            {"player_app": os.fspath(app), "opener": "/usr/bin/open"},
        )
        self.assertTrue(state.is_file())
        self.assertFalse((self.home / ".local").joinpath("share/ok-player").exists())

        self.run_installer("--platform", "macos", "--browser", "chrome", "--uninstall")
        self.assertFalse(native_manifest.exists())
        self.assertFalse((extension_dir / "manifest.json").exists())
        self.assertFalse(state.exists())

    def test_macos_rejects_an_app_without_ok_player_links_and_the_helium_flag(self) -> None:
        self.make_app(["https"])
        completed = self.run_installer(
            "--platform", "macos", "--browser", "chrome", "--apply", expect_success=False
        )
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("does not register ok-player:// links", completed.stderr)
        self.assertFalse((self.home / "Library/Application Support/Google").exists())

        missing = self.run_installer(
            "--platform", "macos", "--browser", "chrome",
            "--player", os.fspath(self.home / "Nowhere/OK Player.app"),
            "--apply", expect_success=False,
        )
        self.assertIn("Pass --player", missing.stderr)

        flag = self.run_installer(
            "--platform", "macos", "--browser", "helium", "--player", os.fspath(self.player),
            "--load-extension", "--apply", expect_success=False,
        )
        self.assertIn("only for the Helium Linux wrapper", flag.stderr)

    def test_linux_chrome_uses_the_google_chrome_config_root(self) -> None:
        self.run_installer(
            "--platform", "linux", "--browser", "chrome", "--player", os.fspath(self.player), "--apply"
        )
        native_manifest = self.home / ".config/google-chrome/NativeMessagingHosts" / f"{HOST_NAME}.json"
        self.assertTrue(native_manifest.is_file())


if __name__ == "__main__":
    unittest.main()
