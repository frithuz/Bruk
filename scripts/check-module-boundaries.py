#!/usr/bin/env python3
"""Check that module crates are built the way an external module would be.

- `factory-module-api` depends on no other `factory-*` crate.
- The native SDK depends on the API and protocol. The protocol only depends on the API.
- Shared module libraries (`factory-acp`) depend on no `factory-*` crate but
  `factory-module-api`.
- Module crates (`factory-module-<name>`) depend on no `factory-*` crate but
  `factory-module-api` and the shared module libraries.

Every kind of dependency counts (normal, dev, build, and platform-specific
ones), and renamed dependencies are checked by the package they point at.
Parses the manifests directly, so it needs no Rust toolchain.

Usage: check-module-boundaries.py [--root <workspace>]
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

MODULE_API = "factory-module-api"
MODULE_PREFIX = "factory-module-"
SHARED_MODULE_LIBRARIES = frozenset({"factory-acp"})
DEPENDENCY_TABLES = ("dependencies", "dev-dependencies", "build-dependencies")


def split_outside_quotes(text: str, separator: str) -> list[str]:
    parts, current, quote = [], "", None
    for char in text:
        if quote:
            current += char
            if char == quote:
                quote = None
        elif char in "\"'":
            quote = char
            current += char
        elif char == separator:
            parts.append(current)
            current = ""
        else:
            current += char
    parts.append(current)
    return [part.strip() for part in parts]


def unquote(text: str) -> str:
    text = text.strip()
    if len(text) >= 2 and text[0] == text[-1] and text[0] in "\"'":
        return text[1:-1]
    return text


def parse_value(text: str):
    text = text.strip()
    if text.startswith("{") and text.endswith("}"):
        table = {}
        for pair in split_outside_quotes(text[1:-1], ","):
            if "=" in pair:
                key, value = pair.split("=", 1)
                table[unquote(key)] = parse_value(value)
        return table
    if text.startswith("[") and text.endswith("]"):
        return [unquote(item) for item in split_outside_quotes(text[1:-1], ",") if item]
    if text in ("true", "false"):
        return text == "true"
    return unquote(text)


def strip_comment(line: str) -> str:
    quote = None
    for index, char in enumerate(line):
        if quote:
            if char == quote:
                quote = None
        elif char in "\"'":
            quote = char
        elif char == "#":
            return line[:index]
    return line


def parse_manifest_minimal(path: Path) -> dict:
    """Enough of TOML for Cargo manifests, for Pythons without `tomllib`: tables, arrays of
    tables, dotted and quoted keys, strings, booleans, arrays and single-line inline tables."""
    data: dict = {}
    table = data
    pending = None  # (table, key, text so far) of a multi-line array
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = strip_comment(raw).strip()
        if pending is not None:
            target, key, text = pending
            text += " " + line
            if "]" in line:
                target[key] = parse_value(text)
                pending = None
            else:
                pending = (target, key, text)
            continue
        if not line:
            continue
        if line.startswith("[[") and line.endswith("]]"):
            entries = data.setdefault(unquote(line[2:-2]), [])
            entries.append({})
            table = entries[-1]
            continue
        if line.startswith("[") and line.endswith("]"):
            table = data
            for part in split_outside_quotes(line[1:-1], "."):
                table = table.setdefault(unquote(part), {})
            continue
        if "=" not in line:
            continue
        key, value = line.split("=", 1)
        keys = [unquote(part) for part in split_outside_quotes(key, ".")]
        target = table
        for part in keys[:-1]:
            target = target.setdefault(part, {})
        value = value.strip()
        if value.startswith("[") and "]" not in value:
            pending = (target, keys[-1], value)
            continue
        target[keys[-1]] = parse_value(value)
    return data


def load_toml_parser():
    try:
        import tomllib  # Python 3.11+

        return lambda path: tomllib.loads(path.read_text(encoding="utf-8"))
    except ModuleNotFoundError:  # pragma: no cover - Python <3.11 fallback
        return parse_manifest_minimal


def dependency_packages(manifest: dict, workspace_deps: dict) -> dict[str, str]:
    """Map each dependency's package name to where it is declared."""
    found: dict[str, str] = {}

    def add(table: dict, where: str) -> None:
        for key, spec in table.items():
            package = key
            if isinstance(spec, dict):
                if spec.get("workspace") is True:
                    shared = workspace_deps.get(key)
                    if isinstance(shared, dict) and shared.get("package"):
                        package = shared["package"]
                if spec.get("package"):
                    package = spec["package"]
            found.setdefault(package, where if package == key else f"{where} (as `{key}`)")

    for name in DEPENDENCY_TABLES:
        add(manifest.get(name, {}), f"[{name}]")
    for target, config in manifest.get("target", {}).items():
        if isinstance(config, dict):
            for name in DEPENDENCY_TABLES:
                add(config.get(name, {}), f"[target.{target}.{name}]")
    return found


def allowed_internal(crate: str) -> frozenset[str] | None:
    """The factory-* crates `crate` may depend on, or None when it isn't checked."""
    if crate == MODULE_API:
        return frozenset()
    if crate == "factory-module-sdk":
        return frozenset({MODULE_API, "factory-module-protocol"})
    if crate == "factory-module-protocol":
        return frozenset({MODULE_API})
    if crate in SHARED_MODULE_LIBRARIES:
        return frozenset({MODULE_API})
    if crate.startswith(MODULE_PREFIX):
        return frozenset({MODULE_API}) | SHARED_MODULE_LIBRARIES
    return None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--root",
        default=str(Path(__file__).resolve().parent.parent),
        help="Workspace root (default: this repository)",
    )
    args = parser.parse_args()
    root = Path(args.root)
    parse = load_toml_parser()

    workspace = parse(root / "Cargo.toml").get("workspace", {})
    workspace_deps = workspace.get("dependencies", {})
    problems: list[str] = []
    checked: list[str] = []

    for member in workspace.get("members", []):
        manifest_path = root / member / "Cargo.toml"
        manifest = parse(manifest_path)
        crate = manifest.get("package", {}).get("name", "")
        allowed = allowed_internal(crate)
        if allowed is None:
            continue
        checked.append(crate)
        for package, where in sorted(dependency_packages(manifest, workspace_deps).items()):
            if package.startswith("factory-") and package not in allowed:
                rule = (
                    "depends on no other factory-* crate"
                    if not allowed
                    else "may only depend on " + ", ".join(sorted(allowed))
                )
                problems.append(
                    f"{crate} depends on {package} in {where} of {member}/Cargo.toml: "
                    f"{crate} {rule} among Bruk's crates."
                )

    if MODULE_API not in checked:
        problems.append(f"{MODULE_API} isn't a workspace member, so nothing was checked.")

    if problems:
        print("Module crate boundaries are broken:", file=sys.stderr)
        for problem in problems:
            print(f"  - {problem}", file=sys.stderr)
        print(
            "Module crates build against factory-module-api alone, as an external module "
            "would; see man/modules/crate.md.",
            file=sys.stderr,
        )
        return 1

    print(f"Module crate boundaries hold for {len(checked)} crate(s): {', '.join(sorted(checked))}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
