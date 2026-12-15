#!/usr/bin/env python3
"""Format repository sources or check that they are already formatted."""

import argparse
import os
import shlex
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
from pathlib import Path

from format_scope import prettier_file, repository_files


REPO_ROOT = Path(__file__).resolve().parents[1]
LOCKED_PYTHON_RUNNER = "codex-rs/scripts/run_locked_python_tool.py"


@dataclass(frozen=True)
class Command:
    args: tuple[str, ...]
    cwd: Path = REPO_ROOT


@dataclass(frozen=True)
class FormatterGroup:
    name: str
    commands: tuple[Command, ...]


@dataclass(frozen=True)
class FormatterResult:
    name: str
    output: str
    returncode: int


def just_formatter_group(*, check: bool) -> FormatterGroup:
    args = ["just", "--unstable", "--fmt"]
    if check:
        args.append("--check")
    return FormatterGroup("Just", (Command(tuple(args)),))


def rust_formatter_group(files: list[Path], *, check: bool) -> FormatterGroup:
    rust_workspace = REPO_ROOT / "codex-rs"
    rust_files = [
        "./" + os.path.relpath(REPO_ROOT / path, rust_workspace)
        for path in files
        if path.suffix == ".rs"
    ]
    # Git supplies every source file, including files Cargo cannot discover.
    # Do not recursively format child modules again or include ignored files.
    args = [
        "rustfmt",
        "--edition",
        "2024",
        "--config-path",
        str(rust_workspace / "rustfmt.toml"),
        "--config",
        "imports_granularity=Item,skip_children=true",
    ]
    if check:
        args.append("--check")
    # Batch relative paths to stay below Windows command-line limits.
    commands = tuple(
        Command(tuple(args + rust_files[start : start + 64]), rust_workspace)
        for start in range(0, len(rust_files), 64)
    )
    return FormatterGroup("Rust", commands)


def buildifier_formatter_group(files: list[Path], *, check: bool) -> FormatterGroup:
    buildifier_files: list[str] = []
    for path in files:
        name = path.name
        if (
            name in {"BUILD", "WORKSPACE", "MODULE.bazel"}
            or name.startswith(("BUILD.", "WORKSPACE."))
            or name.endswith((".BUILD.bazel", ".MODULE.bazel", ".bzl", ".sky"))
            or ".bzl." in name
            or ".sky." in name
        ):
            buildifier_files.append("./" + path.as_posix())
    if not buildifier_files:
        return FormatterGroup("Bazel/Starlark", ())

    # Invoke DotSlash explicitly because Windows does not honor shebangs.
    buildifier_args = [
        "dotslash",
        str(REPO_ROOT / "tools" / "buildifier"),
        "-mode=check" if check else "-mode=fix",
        "-lint=off",
        *buildifier_files,
    ]
    return FormatterGroup("Bazel/Starlark", (Command(tuple(buildifier_args)),))


def python_sdk_formatter_group(files: list[str], *, check: bool) -> FormatterGroup:
    # Each `--project` retains its local dependency and Ruff configuration context.
    uv_run_args = [
        sys.executable,
        LOCKED_PYTHON_RUNNER,
        "--project",
        "sdk/python",
        "--only-group",
        "format",
    ]
    format_args = [
        *uv_run_args,
        "ruff",
        "format",
    ]
    if check:
        format_args.append("--check")
        # `ruff check --diff` reports lint-driven rewrites without changing files.
        # It is the check-mode counterpart of `--fix --fix-only`, not a full lint gate.
        lint_args = ["ruff", "check", "--diff"]
    else:
        # Ruff's lint fixer and formatter are separate passes: the first applies
        # fixable lint rewrites, while the second formats source layout.
        lint_args = ["ruff", "check", "--fix", "--fix-only"]

    return FormatterGroup(
        "Python SDK",
        (
            Command((*uv_run_args, *lint_args, "--force-exclude", *files)),
            Command((*format_args, "--force-exclude", *files)),
        ),
    )


def python_scripts_formatter_group(files: list[str], *, check: bool) -> FormatterGroup:
    args = [
        sys.executable,
        LOCKED_PYTHON_RUNNER,
        "--project",
        "scripts",
        "ruff",
        "format",
    ]
    if check:
        args.append("--check")
    args.extend(["--force-exclude", *files])
    return FormatterGroup("Python scripts", (Command(tuple(args)),))


def formatter_groups(
    *, check: bool, full: bool, prettier: bool
) -> list[FormatterGroup]:
    files = repository_files(REPO_ROOT, full=full)
    if prettier:
        paths = ["./" + path.as_posix() for path in files if prettier_file(path)]
        if not paths:
            return []
        return [
            FormatterGroup(
                "Prettier", (Command(("pnpm", "exec", "prettier", "--check", *paths)),)
            )
        ]

    groups = [
        rust_formatter_group(files, check=check),
        buildifier_formatter_group(files, check=check),
    ]
    if Path("justfile") in files:
        groups.append(just_formatter_group(check=check))

    sdk, scripts = [], []
    for path in files:
        if path.suffix in {".py", ".pyi", ".ipynb"}:
            target = sdk if path.parts[:2] == ("sdk", "python") else scripts
            target.append("./" + path.as_posix())
    if sdk:
        groups.append(
            python_sdk_formatter_group(["sdk/python"] if full else sdk, check=check)
        )
    if scripts:
        groups.append(
            python_scripts_formatter_group(["."] if full else scripts, check=check)
        )
    return [group for group in groups if group.commands]


def run_formatter_group(group: FormatterGroup) -> FormatterResult:
    """Run one formatter group sequentially and return its buffered output."""
    for command in group.commands:
        try:
            process = subprocess.run(
                command.args,
                cwd=command.cwd,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                check=False,
            )
        except OSError as error:
            output = f"$ {shlex.join(command.args)}\n{error}\n"
            return FormatterResult(group.name, output, 1)

        if process.returncode != 0:
            output = f"$ {shlex.join(command.args)}\n{process.stdout}"
            if process.stdout and not process.stdout.endswith("\n"):
                output += "\n"
            return FormatterResult(group.name, output, process.returncode)

    return FormatterResult(group.name, "", 0)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--check",
        action="store_true",
        help="check formatting without modifying files",
    )
    parser.add_argument(
        "--all", action="store_true", help="format the entire repository"
    )
    parser.add_argument(
        "--check-prettier", action="store_true", help="only check Prettier files"
    )
    args = parser.parse_args()
    groups = formatter_groups(
        check=args.check, full=args.all, prettier=args.check_prettier
    )
    if not groups:
        return 0

    failures: list[str] = []
    with ThreadPoolExecutor(max_workers=len(groups)) as executor:
        futures = [executor.submit(run_formatter_group, group) for group in groups]
        for future in as_completed(futures):
            result = future.result()
            if result.returncode != 0:
                failures.append(result.name)
                print(f"==> {result.name} formatter failed", file=sys.stderr)
                print(result.output, end="", file=sys.stderr)

    if failures:
        print(f"Formatting failed: {', '.join(failures)}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
