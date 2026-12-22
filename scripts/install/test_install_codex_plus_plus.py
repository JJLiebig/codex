#!/usr/bin/env python3

from collections.abc import Iterator
from contextlib import contextmanager, ExitStack
import hashlib
import os
from pathlib import Path
from queue import Empty, SimpleQueue
import shutil
import subprocess
import tempfile
from threading import Thread
import unittest


INSTALL_SCRIPT = Path(__file__).with_name("install-codex-plus-plus.ps1")
SHELL_INSTALL_SCRIPT = Path(__file__).with_name("install-codex-plus-plus.sh")
SHIM_WATCHDOG_SECONDS = 10


@unittest.skipUnless(os.name == "nt", "Windows installer test")
class InstallCodexPlusPlusTest(unittest.TestCase):
    def test_failed_identity_lookup_releases_claim_without_launching(self) -> None:
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp_dir:
            root = Path(temp_dir)
            shim_dir = root / "bin"
            run_installer(create_package(root / "package"), shim_dir, root / "home")
            (shim_dir / "codex.ps1").write_text(
                "[Console]::Out.WriteLine('123 456')\nexit 1\n", encoding="ascii"
            )
            result = subprocess.run(
                [str(shim_dir / "codex.cmd"), "/c", "exit", "17"],
                timeout=SHIM_WATCHDOG_SECONDS,
            )
            self.assertEqual(result.returncode, 1)
            self.assertEqual(list(shim_dir.glob(".codex-plus-plus-identity.*")), [])

    def test_cmd_upgrade_runs_the_command_once(self) -> None:
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp_dir:
            root = Path(temp_dir)
            shim_dir = root / "bin"
            home = root / "home"
            package = create_package(root / "package")
            run_installer(package, shim_dir, home)
            previous = Path(__file__).with_name("codex-fork2.cmd.txt").read_text()
            (root / "probe.cmd").write_text(
                "@echo ready\n@pause >nul\n@exit /b 17\n", encoding="ascii"
            )
            for lookup in (False, True):
                for newline in ("\n", "\r\n"):
                    with self.subTest(newline=newline, lookup=lookup):
                        old = previous.rstrip().replace("\n", newline).encode("ascii")
                        shim = shim_dir / "codex.cmd"
                        shim.write_bytes(old)
                        (shim_dir / ".codex-plus-plus-shim").write_text(
                            hashlib.sha256(old).hexdigest().upper(), encoding="ascii"
                        )
                        if lookup:
                            (shim_dir / "codex.ps1").write_text(
                                "[Console]::Error.WriteLine('lookup')\n"
                                "$null = [Console]::ReadLine()\n"
                                "[Console]::Out.WriteLine('123 456')\n",
                                encoding="ascii",
                            )
                        with subprocess.Popen(
                            ["cmd.exe", "/d", "/c", str(shim), "/d", "/c", "probe.cmd"],
                            cwd=root,
                            stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT,
                        ) as process:
                            self.assertEqual(
                                read_shim_line(process), b"lookup" if lookup else b"ready"
                            )
                            run_installer(package, shim_dir, home)
                            output, _ = process.communicate(b"\n", timeout=SHIM_WATCHDOG_SECONDS)
                            self.assertEqual(output, b"ready\r\n" if lookup else b"")
                            self.assertEqual(process.returncode, 17)

    def test_concurrent_cmd_launches_lease_their_own_processes(self) -> None:
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp_dir:
            root = Path(temp_dir)
            shim_dir = root / "bin"
            home = root / "home"
            run_installer(create_package(root / "package"), shim_dir, home)
            leases = shim_dir / ".codex-plus-plus-leases"
            generation = leases / only_release(home).name
            # Force a collision even if the runner schedules launches across seconds.
            occupied = shim_dir / ".codex-plus-plus-identity.42.0"
            occupied.mkdir()
            sentinel = occupied / "parent"
            sentinel.write_bytes(b"123 456")
            (root / "probe.cmd").write_text(
                '@for %%L in ("%CODEX_PLUS_PLUS_LEASE%") do @echo %%~nxL\n'
                "@pause >nul\n",
                encoding="ascii",
            )
            with ExitStack() as stack:
                processes = [
                    stack.enter_context(
                        subprocess.Popen(
                            [
                                "cmd.exe", "/d", "/c", str(shim_dir / "codex.cmd"),
                                "/d", "/c", "probe.cmd",
                            ],
                            cwd=root,
                            env=dict(os.environ, RANDOM="42"),
                            stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE,
                        )
                    )
                    for _ in range(10)
                ]
                reported = [read_shim_line(process) for process in processes]
                ids = ",".join(str(process.pid) for process in processes)
                ticks = subprocess.check_output(
                    [
                        "powershell.exe", "-NoProfile", "-Command",
                        f"{ids} | ForEach-Object {{ "
                        "(Get-Process -Id $_).StartTime.ToUniversalTime().Ticks }",
                    ],
                    text=True,
                ).splitlines()
                for process, started, line in zip(processes, ticks, reported, strict=True):
                    lease = generation / f"cmd.{process.pid}.{started}.lease"
                    self.assertEqual(line, lease.name.encode("ascii"))
                    self.assertTrue(lease.is_file())
                self.assertEqual(list(shim_dir.glob(".codex-plus-plus-identity.*")), [occupied])
                self.assertEqual(sentinel.read_bytes(), b"123 456")
                for process in processes:
                    process.communicate(b"\n", timeout=SHIM_WATCHDOG_SECONDS)
                    self.assertEqual(process.returncode, 0)
            self.assertEqual(list(generation.glob("cmd.*.lease")), [])

    def test_concurrent_installs_leave_the_pointer_on_an_existing_release(self) -> None:
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp_dir:
            root = Path(temp_dir)
            package_dir = create_package(root / "package")
            shim_dir = root / "install" / "bin"
            codex_home = root / "codex-home"
            processes = [
                subprocess.Popen(
                    installer_command(package_dir, shim_dir),
                    env=installer_env(codex_home),
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                for _ in range(2)
            ]

            results = [process.communicate() for process in processes]
            for process, (stdout, stderr) in zip(processes, results, strict=True):
                self.assertEqual(process.returncode, 0, f"{stdout}\n{stderr}")
            target_dir = current_target_dir(shim_dir)
            self.assertTrue((target_dir / "codex.exe").is_file())
            self.assertEqual(len(release_dirs(codex_home)), 2)

    def test_remove_serializes_with_install(self) -> None:
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp_dir:
            root = Path(temp_dir)
            package_dir = create_package(root / "package")
            shim_dir = root / "install" / "bin"
            codex_home = root / "codex-home"
            run_installer(package_dir, shim_dir, codex_home)
            other_codex_home = root / "other-codex-home"
            processes = [
                subprocess.Popen(
                    command,
                    env=environment,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                for command, environment in (
                    (
                        installer_command(package_dir, shim_dir),
                        installer_env(codex_home),
                    ),
                    (remove_command(shim_dir), installer_env(other_codex_home)),
                )
            ]

            results = [process.communicate() for process in processes]
            for process, (stdout, stderr) in zip(processes, results, strict=True):
                self.assertEqual(process.returncode, 0, f"{stdout}\n{stderr}")
            installed = [
                (shim_dir / name).exists()
                for name in (
                    "codex.ps1",
                    "codex.cmd",
                    ".codex-plus-plus-current",
                    ".codex-plus-plus-shim",
                )
            ]
            self.assertIn(installed, ([True] * 4, [False] * 4))
            if all(installed):
                self.assertTrue((current_target_dir(shim_dir) / "codex.exe").is_file())

    def test_install_rejects_a_release_store_inside_the_source_package(self) -> None:
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp_dir:
            package_dir = create_package(Path(temp_dir) / "package")
            result = invoke_installer(package_dir, package_dir / "bin", package_dir)

            self.assertNotEqual(result.returncode, 0)
            self.assertIn(
                "managed install paths must be outside the source package",
                " ".join(result.stderr.split()),
            )

    def test_different_shims_keep_independent_release_namespaces(self) -> None:
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp_dir:
            root = Path(temp_dir)
            package_dir = create_package(root / "package")
            codex_home = root / "codex-home"
            first_shim_dir = root / "first-install" / "bin"
            second_shim_dir = root / "second-install" / "bin"

            run_installer(package_dir, first_shim_dir, codex_home)
            first_target_dir = current_target_dir(first_shim_dir)
            run_installer(package_dir, second_shim_dir, codex_home)

            self.assertTrue((first_target_dir / "codex.exe").is_file())
            self.assertTrue(
                (current_target_dir(second_shim_dir) / "codex.exe").is_file()
            )

    def test_custom_shim_reinstall_passes_directory_to_children(self) -> None:
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp_dir:
            root = Path(temp_dir)
            package_dir = create_package(root / "package")
            shim_dir = root / "custom shim" / "bin"
            codex_home = root / "codex-home"

            run_installer(package_dir, shim_dir, codex_home)
            run_installer(package_dir, shim_dir, codex_home)
            self.assertIn(
                "CODEX_PLUS_PLUS_SHIM_DIR",
                (shim_dir / "codex.cmd").read_text(encoding="utf-8"),
            )
            self.assertIn(
                "CODEX_PLUS_PLUS_SHIM_DIR",
                (shim_dir / "codex.ps1").read_text(encoding="utf-8-sig"),
            )
            command = (
                "echo %CODEX_PLUS_PLUS_SHIM_DIR%&echo argument with spaces&exit /b 23"
            )
            launchers = (
                [str(shim_dir / "codex.cmd")],
                [
                    "powershell.exe",
                    "-NoProfile",
                    "-File",
                    str(shim_dir / "codex.ps1"),
                ],
            )
            for launcher in launchers:
                with self.subTest(launcher=launcher[0]):
                    launched = subprocess.run(
                        [*launcher, "/d", "/s", "/c", command],
                        capture_output=True,
                        check=False,
                        text=True,
                    )
                    self.assertEqual(launched.returncode, 23, launched.stderr)
                    self.assertEqual(
                        launched.stdout.splitlines(),
                        [str(shim_dir.resolve()), "argument with spaces"],
                    )

    def test_install_rejects_a_shim_inside_the_release_store(self) -> None:
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp_dir:
            root = Path(temp_dir)
            package_dir = create_package(root / "package")
            codex_home = root / "codex-home"
            shim_dir = (
                codex_home
                / "packages"
                / "codex-plus-plus"
                / "releases"
                / "shim"
                / "bin"
            )
            result = invoke_installer(package_dir, shim_dir, codex_home)

            self.assertNotEqual(result.returncode, 0)
            self.assertIn(
                "shim and release directories must not overlap",
                result.stderr,
            )

    def test_install_rejects_a_release_store_aliased_into_source_package(self) -> None:
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp_dir:
            root = Path(temp_dir)
            package_dir = create_package(root / "package")
            codex_home = root / "codex-home-alias"
            codex_home.symlink_to(package_dir, target_is_directory=True)
            result = invoke_installer(
                package_dir,
                root / "install" / "bin",
                codex_home,
            )

            self.assertNotEqual(result.returncode, 0)
            self.assertIn(
                "managed install paths must be outside the source package",
                " ".join(result.stderr.split()),
            )

    def test_install_switches_generations_and_prunes_only_unlocked_releases(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp_dir:
            root = Path(temp_dir) / "täst"
            root.mkdir()
            package_dir = create_package(root / "package")
            shim_dir = root / "install" / "bin"
            codex_home = root / "codex-home"

            run_installer(package_dir, shim_dir, codex_home)
            first_release = only_release(codex_home)
            shim = (shim_dir / "codex.ps1").read_text(encoding="utf-8-sig")
            self.assertNotIn(str(package_dir), shim)
            self.assertIn(".codex-plus-plus-current", shim)
            self.assertEqual(current_target_dir(shim_dir), first_release / "bin")
            launched = subprocess.run(
                [str(shim_dir / "codex.cmd"), "/c", "exit", "0", "foo)"],
                capture_output=True,
                check=False,
            )
            self.assertEqual(launched.returncode, 0, launched.stderr)
            launched = subprocess.run(
                [
                    "powershell.exe",
                    "-NoProfile",
                    "-File",
                    str(shim_dir / "codex.ps1"),
                    "/c",
                    "exit",
                    "0",
                ],
                capture_output=True,
                check=False,
            )
            self.assertEqual(launched.returncode, 0, launched.stderr)

            with running_shim(
                [
                    str(shim_dir / "codex.cmd"),
                    "/d",
                    "/q",
                    "/c",
                    "(echo ready& pause >nul)",
                ]
            ):
                run_installer(package_dir, shim_dir, codex_home)
                run_installer(package_dir, shim_dir, codex_home)
                releases = release_dirs(codex_home)
                self.assertEqual(len(releases), 3)
                self.assertIn(first_release, releases)

            stale_lease = (
                shim_dir
                / ".codex-plus-plus-leases"
                / first_release.name
                / "cmd.999999.1.lease"
            )
            stale_lease.write_bytes(b"")
            run_installer(package_dir, shim_dir, codex_home)
            releases = release_dirs(codex_home)
            self.assertEqual(len(releases), 2)
            self.assertNotIn(first_release, releases)
            self.assertEqual(current_target_dir(shim_dir), releases[-1] / "bin")


@unittest.skipIf(os.name == "nt", "POSIX installer test")
class InstallCodexPlusPlusShellTest(unittest.TestCase):
    def test_custom_shim_reinstall_passes_directory_to_child(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            package_dir = create_posix_package(root / "package")
            shim_dir = root / "custom shim" / "bin"
            codex_home = root / "codex-home"

            run_shell_installer(package_dir, shim_dir, codex_home)
            run_shell_installer(package_dir, shim_dir, codex_home)
            shim = shim_dir / "codex"
            alias = root / "codex-alias"
            alias.symlink_to(shim)
            self.assertIn(
                "CODEX_PLUS_PLUS_SHIM_DIR",
                shim.read_text(encoding="utf-8"),
            )
            launched = subprocess.run(
                [str(alias), "provenance", "argument with spaces", "23"],
                capture_output=True,
                check=False,
                text=True,
            )

            self.assertEqual(launched.returncode, 23, launched.stderr)
            self.assertEqual(
                launched.stdout.splitlines(),
                [str(shim_dir.resolve()), "argument with spaces"],
            )

    def test_concurrent_installs_publish_a_valid_generation(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            package_dir = create_posix_package(root / "package")
            shim_dir = root / "install" / "bin"
            codex_home = root / "codex-home"
            command = shell_installer_command(package_dir, shim_dir)
            processes = [
                subprocess.Popen(
                    command,
                    env=installer_env(codex_home),
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                for _ in range(2)
            ]

            results = [process.communicate() for process in processes]
            for process, (stdout, stderr) in zip(processes, results, strict=True):
                self.assertEqual(process.returncode, 0, f"{stdout}\n{stderr}")
            generation = (
                (shim_dir / ".codex-plus-plus-current")
                .read_text(encoding="utf-8")
                .strip()
            )
            releases = release_dirs(codex_home)
            self.assertEqual(len(releases), 2)
            self.assertIn(generation, {release.name for release in releases})

    def test_remove_serializes_with_install(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            package_dir = create_posix_package(root / "package")
            shim_dir = root / "install" / "bin"
            codex_home = root / "codex-home"
            run_shell_installer(package_dir, shim_dir, codex_home)
            processes = [
                subprocess.Popen(
                    command,
                    env=installer_env(codex_home),
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                for command in (
                    shell_installer_command(package_dir, shim_dir),
                    shell_remove_command(shim_dir),
                )
            ]

            results = [process.communicate() for process in processes]
            for process, (stdout, stderr) in zip(processes, results, strict=True):
                self.assertEqual(process.returncode, 0, f"{stdout}\n{stderr}")
            installed = [
                (shim_dir / name).exists()
                for name in ("codex", ".codex-plus-plus-current")
            ]
            self.assertIn(installed, ([True, True], [False, False]))

    def test_install_rejects_a_release_store_aliased_into_source_package(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            package_dir = create_posix_package(root / "package")
            managed_dir = package_dir / "managed"
            managed_dir.mkdir()
            codex_home = root / "codex-home"
            codex_home.mkdir()
            (codex_home / "packages").symlink_to(
                managed_dir,
                target_is_directory=True,
            )
            result = subprocess.run(
                shell_installer_command(package_dir, root / "install" / "bin"),
                capture_output=True,
                check=False,
                env=installer_env(codex_home),
                text=True,
            )

            self.assertNotEqual(result.returncode, 0)
            self.assertIn(
                "managed install paths must be outside the source package",
                result.stderr,
            )

    def test_install_copies_package_and_preserves_active_generation(self) -> None:
        with tempfile.TemporaryDirectory() as temp_dir:
            root = Path(temp_dir)
            package_dir = create_posix_package(root / "package")
            shim_dir = root / "install" / "bin"
            codex_home = root / "codex-home"

            run_shell_installer(package_dir, shim_dir, codex_home)
            first_release = only_release(codex_home)
            stale_chooser = (
                shim_dir / ".codex-plus-plus-install-locks" / "choosing.999999.stale"
            )
            stale_chooser.write_text("999999\nold process\n", encoding="utf-8")
            abandoned_staging = first_release.parent / ".staging.abandoned"
            abandoned_staging.mkdir()
            (abandoned_staging / "partial").write_bytes(b"partial")
            moved_package_dir = root / "package-away"
            package_dir.rename(moved_package_dir)
            launched = subprocess.run(
                [str(shim_dir / "codex"), "hello"],
                capture_output=True,
                check=False,
                text=True,
            )
            moved_package_dir.rename(package_dir)
            self.assertEqual(launched.returncode, 0, launched.stderr)
            self.assertEqual(launched.stdout, "hello\n")

            with running_shim([str(shim_dir / "codex"), "wait"]):
                run_shell_installer(package_dir, shim_dir, codex_home)
                run_shell_installer(package_dir, shim_dir, codex_home)
                releases = release_dirs(codex_home)
                self.assertEqual(len(releases), 3)
                self.assertIn(first_release, releases)
                self.assertFalse(abandoned_staging.exists())

            first_lease_dir = shim_dir / ".codex-plus-plus-leases" / first_release.name
            (first_lease_dir / ".pruning").write_bytes(b"")
            (first_lease_dir / f"sh.{os.getpid()}").write_text(
                "mismatched process start\n",
                encoding="utf-8",
            )
            run_shell_installer(package_dir, shim_dir, codex_home)
            releases = release_dirs(codex_home)
            self.assertEqual(len(releases), 2)
            self.assertNotIn(first_release, releases)


def read_shim_line(process: subprocess.Popen[bytes]) -> bytes:
    stdout = process.stdout
    assert stdout is not None
    ready: SimpleQueue[bytes] = SimpleQueue()
    # A reader thread also supports Windows anonymous pipes.
    Thread(target=lambda: ready.put(stdout.readline()), daemon=True).start()
    try:
        return ready.get(timeout=SHIM_WATCHDOG_SECONDS).rstrip(b"\r\n")
    except Empty as exc:
        raise AssertionError("shim child did not report readiness") from exc


@contextmanager
def running_shim(command: list[str]) -> Iterator[None]:
    with subprocess.Popen(
        command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0
    ) as process:
        assert process.stdin is not None and process.stdout is not None
        try:
            line = read_shim_line(process)
            if line != b"ready":
                raise AssertionError(f"unexpected shim child output: {line!r}")
            yield
        finally:
            try:
                process.stdin.write(b"\n")
            except BrokenPipeError:
                pass
            finally:
                process.stdin.close()
            try:
                process.wait(timeout=SHIM_WATCHDOG_SECONDS)
            except subprocess.TimeoutExpired:
                process.kill()
                raise
        if process.returncode != 0:
            raise AssertionError(f"shim exited with status {process.returncode}")


def create_package(package_dir: Path) -> Path:
    (package_dir / "bin").mkdir(parents=True)
    (package_dir / "codex-package.json").write_text("{}\n", encoding="utf-8")
    shutil.copy2(os.environ["COMSPEC"], package_dir / "bin" / "codex.exe")
    return package_dir


def create_posix_package(package_dir: Path) -> Path:
    (package_dir / "bin").mkdir(parents=True)
    (package_dir / "codex-package.json").write_text("{}\n", encoding="utf-8")
    target = package_dir / "bin" / "codex"
    target.write_text(
        "#!/bin/sh\n"
        'if [ "${1-}" = provenance ]; then\n'
        '  printf \'%s\\n\' "$CODEX_PLUS_PLUS_SHIM_DIR" "${2-}"\n'
        '  exit "${3-}"\n'
        "fi\n"
        'if [ "${1-}" = wait ]; then\n'
        "  printf 'ready\\n'\n"
        "  IFS= read -r line\n"
        "  exit $?\n"
        "fi\n"
        "printf '%s\\n' \"${1-}\"\n",
        encoding="utf-8",
    )
    target.chmod(0o755)
    return package_dir


def run_installer(package_dir: Path, shim_dir: Path, codex_home: Path) -> None:
    result = invoke_installer(package_dir, shim_dir, codex_home)
    if result.returncode != 0:
        raise AssertionError(f"installer failed:\n{result.stdout}\n{result.stderr}")


def invoke_installer(
    package_dir: Path,
    shim_dir: Path,
    codex_home: Path,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        installer_command(package_dir, shim_dir),
        capture_output=True,
        check=False,
        env=installer_env(codex_home),
        text=True,
    )


def installer_command(package_dir: Path, shim_dir: Path) -> list[str]:
    return [
        "powershell.exe",
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        str(INSTALL_SCRIPT),
        "-TargetExe",
        str(package_dir / "bin" / "codex.exe"),
        "-ShimDir",
        str(shim_dir),
        "-Install",
    ]


def remove_command(shim_dir: Path) -> list[str]:
    return [
        "powershell.exe",
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        str(INSTALL_SCRIPT),
        "-ShimDir",
        str(shim_dir),
        "-Remove",
    ]


def installer_env(codex_home: Path) -> dict[str, str]:
    env = os.environ.copy()
    env["CODEX_HOME"] = str(codex_home)
    return env


def run_shell_installer(
    package_dir: Path,
    shim_dir: Path,
    codex_home: Path,
) -> None:
    result = subprocess.run(
        shell_installer_command(package_dir, shim_dir),
        capture_output=True,
        check=False,
        env=installer_env(codex_home),
        text=True,
    )
    if result.returncode != 0:
        raise AssertionError(f"installer failed:\n{result.stdout}\n{result.stderr}")


def shell_installer_command(package_dir: Path, shim_dir: Path) -> list[str]:
    return [
        "sh",
        str(SHELL_INSTALL_SCRIPT),
        "--target-exe",
        str(package_dir / "bin" / "codex"),
        "--shim-dir",
        str(shim_dir),
        "--install",
    ]


def shell_remove_command(shim_dir: Path) -> list[str]:
    return [
        "sh",
        str(SHELL_INSTALL_SCRIPT),
        "--shim-dir",
        str(shim_dir),
        "--remove",
    ]


def current_target_dir(shim_dir: Path) -> Path:
    generation = (
        (shim_dir / ".codex-plus-plus-current").read_text(encoding="utf-8").strip()
    )
    return (shim_dir / ".codex-plus-plus-generations" / generation).resolve()


def release_dirs(codex_home: Path) -> list[Path]:
    releases_root = codex_home / "packages" / "codex-plus-plus" / "releases"
    return sorted(
        path
        for releases_dir in releases_root.iterdir()
        for path in releases_dir.iterdir()
        if not path.name.startswith(".")
    )


def only_release(codex_home: Path) -> Path:
    releases = release_dirs(codex_home)
    if len(releases) != 1:
        raise AssertionError(f"expected one release, got {releases}")
    return releases[0]


if __name__ == "__main__":
    unittest.main()
