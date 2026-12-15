"""Select Codex++ formatting inputs from Git, relative to the repository root."""

import os
import subprocess
from pathlib import Path


def repository_files(root: Path, *, full: bool) -> list[Path]:
    def git(*args: str) -> bytes:
        return subprocess.check_output(["git", *args], cwd=root)

    if full:
        names = git("ls-files", "-z", "--cached", "--others", "--exclude-standard")
    elif base := os.environ.get("FORMAT_BASE"):
        # CI checks the synthetic merge against its base, excluding job artifacts.
        names = git("diff", "--name-only", "-z", base, "HEAD", "--")
    else:
        # A local-only clone may have no remote tracking refs.
        base = "origin/main" if git("branch", "-r", "--list", "origin/main") else "main"
        ancestor = git("merge-base", base, "HEAD").decode().strip()
        names = git("diff", "--name-only", "-z", ancestor, "--")
        names += git("ls-files", "-z", "--others", "--exclude-standard")

    paths = {Path(os.fsdecode(name)) for name in names.split(b"\0") if name}
    return sorted(
        path
        for path in paths
        if (root / path).is_file() and not (root / path).is_symlink()
    )


def prettier_file(path: Path) -> bool:
    # Match the root package.json format script.
    return (
        (path.parent == Path(".") and path.suffix in {".md", ".json"})
        or (path.parent == Path("docs") and path.suffix == ".md")
        or (path.parent == Path(".github/workflows") and path.suffix == ".yml")
        or (path.suffix == ".js" and len(path.parts) > 1)
    )
