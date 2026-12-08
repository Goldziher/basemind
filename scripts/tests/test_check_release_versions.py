"""The release-version gate covers the vendored fork crates and the requirements on them."""

import importlib.util
import shutil
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]
VERSION = "0.36.0"
MANIFESTS = [
    "Cargo.toml",
    "crates/basemind-engine/Cargo.toml",
    "crates/basemind-agents/Cargo.toml",
    "crates/basemind-component-protocol/Cargo.toml",
    "crates/lsp-positions/Cargo.toml",
    "crates/stack-graphs/Cargo.toml",
    "crates/tree-sitter-graph/Cargo.toml",
    "crates/tree-sitter-stack-graphs/Cargo.toml",
]


def load_checker() -> ModuleType:
    """Load scripts/check_release_versions.py as a module."""
    spec = importlib.util.spec_from_file_location("check_release_versions", ROOT / "scripts/check_release_versions.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class ForkVersionTests(unittest.TestCase):
    """A tree whose manifests are copied from the repository, then rewritten to one version."""

    def setUp(self) -> None:
        self.module = load_checker()
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        for rel in MANIFESTS:
            target = self.root / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / rel, target)

    def problems(self, version: str) -> list[str]:
        """Disagreements in the Cargo manifests only; the other surfaces are absent from the tree."""
        return [line for line in self.module.check(self.root, version) if line.startswith(("crates/", "Cargo.toml"))]

    def rewrite(self, rel: str, old: str, new: str) -> None:
        path = self.root / rel
        path.write_text(path.read_text(encoding="utf-8").replace(old, new), encoding="utf-8")

    def test_every_fork_is_a_surface(self) -> None:
        surfaces = {rel for rel, _, _ in self.module.SURFACES}
        for crate in (
            "lsp-positions",
            "stack-graphs",
            "tree-sitter-graph",
            "tree-sitter-stack-graphs",
        ):
            self.assertIn(f"crates/{crate}/Cargo.toml", surfaces)

    def test_repository_forks_disagree_with_a_different_release(self) -> None:
        for rel, pattern in (
            ("crates/lsp-positions/Cargo.toml", r'(?m)^(version = ")[^"]+(")'),
            (
                "crates/stack-graphs/Cargo.toml",
                r'(package = "basemind-lsp-positions", version = ")[^"]+(")',
            ),
        ):
            path = self.root / rel
            path.write_text(
                self.module.re.sub(pattern, r"\g<1>0.3.6\g<2>", path.read_text(encoding="utf-8"), count=1),
                encoding="utf-8",
            )
        lines = self.problems(VERSION)
        self.assertIn("crates/lsp-positions/Cargo.toml: expected 0.36.0, got 0.3.6", lines)
        self.assertIn(
            "crates/stack-graphs/Cargo.toml: basemind-lsp-positions requirement expected 0.36.0, got 0.3.6",
            lines,
        )

    def test_forks_and_requirements_at_one_version_pass(self) -> None:
        for rel in MANIFESTS:
            path = self.root / rel
            text = path.read_text(encoding="utf-8")
            text = self.module.re.sub(r'(?m)^version = "[^"]+"$', f'version = "{VERSION}"', text)
            text = self.module.re.sub(
                r'(package = "basemind-[a-z-]+", version = ")[^"]+(")',
                rf"\g<1>{VERSION}\g<2>",
                text,
            )
            text = self.module.re.sub(
                r'(?m)^(basemind-(?:agents|engine|component-protocol) = \{ version = ")[^"]+(")',
                rf"\g<1>{VERSION}\g<2>",
                text,
            )
            path.write_text(text, encoding="utf-8")
        self.assertEqual([], self.problems(VERSION))

    def test_a_stale_protocol_requirement_is_reported(self) -> None:
        self.rewrite(
            "Cargo.toml",
            'basemind-component-protocol = { version = "0.',
            'basemind-component-protocol = { version = "9.',
        )
        lines = self.problems(VERSION)
        self.assertIn("Cargo.toml: expected 0.36.0, got 9.35.0", lines)

    def test_a_stale_requirement_on_a_fork_is_reported(self) -> None:
        self.rewrite(
            "crates/tree-sitter-stack-graphs/Cargo.toml",
            'package = "basemind-stack-graphs", version = "',
            'package = "basemind-stack-graphs", version = "9.',
        )
        lines = self.problems(VERSION)
        self.assertTrue(
            any(
                "crates/tree-sitter-stack-graphs/Cargo.toml: basemind-stack-graphs requirement" in line
                for line in lines
            )
        )

    def test_a_missing_requirement_is_reported(self) -> None:
        self.rewrite(
            "crates/stack-graphs/Cargo.toml",
            'package = "basemind-lsp-positions"',
            'package = "other"',
        )
        self.assertIn(
            "crates/stack-graphs/Cargo.toml: no basemind-lsp-positions requirement (expected 0.36.0)",
            self.problems(VERSION),
        )


if __name__ == "__main__":
    unittest.main()
