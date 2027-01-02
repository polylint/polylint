"""Verify release version synchronization against real native plugin generation."""

import json
import os
import shutil
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

DOC_EXAMPLES = [
    "website/src/content/docs/start/installation.mdx",
    "website/src/content/docs/reference/cli.mdx",
    "website/src/content/docs/guides/baselines.mdx",
]


class ReleaseBumpTests(unittest.TestCase):
    """Exercise isolated copied sources without modifying the checkout."""

    def setUp(self) -> None:
        """Copy only release inputs; build artifacts and caches are not required."""
        temporary = tempfile.TemporaryDirectory(prefix="poly-release-contract-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        source = Path(__file__).resolve().parents[2]
        # `plugin` is copied whole, generated outputs included, as a release checkout has them:
        # generating from sources alone is not a fixed point (the recorded source hash covers an
        # output), so the first generation inside an empty tree verifies as stale.
        for directory in [".ai-rulez", "plugin", "npm-package", "pip-package", "mise-tasks"]:
            shutil.copytree(
                source / directory,
                self.root / directory,
                ignore=shutil.ignore_patterns("node_modules", "bin", "dist", "*.tgz", "__pycache__"),
            )
        for filename in [
            "Cargo.toml",
            "poly.toml",
            "package.json",
            "mise.toml",
            "README.md",
            "server.json",
            *DOC_EXAMPLES,
        ]:
            (self.root / filename).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source / filename, self.root / filename)
        (self.root / "components").mkdir()
        shutil.copy2(source / "components/Cargo.toml", self.root / "components/Cargo.toml")
        (self.root / "components-secrets").mkdir()
        shutil.copy2(source / "components-secrets/Cargo.toml", self.root / "components-secrets/Cargo.toml")
        (self.root / "components-r").mkdir()
        shutil.copy2(source / "components-r/Cargo.toml", self.root / "components-r/Cargo.toml")
        (self.root / "components-rbcop").mkdir()
        shutil.copy2(source / "components-rbcop/Cargo.toml", self.root / "components-rbcop/Cargo.toml")
        (self.root / "crates/polylint").mkdir(parents=True)
        shutil.copy2(source / "crates/polylint/Cargo.toml", self.root / "crates/polylint/Cargo.toml")
        (self.root / "components-tsrs").mkdir()
        shutil.copy2(source / "components-tsrs/Cargo.toml", self.root / "components-tsrs/Cargo.toml")
        for crate in ["polylint-tsrs", "polylint-js-types"]:
            directory = Path("components-tsrs/crates") / crate
            (self.root / directory).mkdir(parents=True)
            for filename in ["Cargo.toml", "README.md"]:
                shutil.copy2(source / directory / filename, self.root / directory / filename)

    def run_bump(self, version: str) -> subprocess.CompletedProcess[str]:
        """Use the actual CLI with Cargo dependency updates deliberately disabled."""
        return subprocess.run(
            ["bash", "mise-tasks/release/bump.sh", version],
            cwd=self.root,
            env={
                **os.environ,
                "SKIP_CARGO_UPDATE": "1",
                "MISE_TRUSTED_CONFIG_PATHS": str(self.root),
                "MISE_TASK_RUN_AUTO_INSTALL": "false",
            },
            capture_output=True,
            text=True,
            check=False,
        )

    def test_should_bump_every_product_bundle_without_requiring_an_index_version(self) -> None:
        """The native root marketplace resolves a member instead of duplicating its version."""
        result = self.run_bump("0.29.1")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        author = tomllib.loads((self.root / "plugin/.ai-rulez/config.plugins.toml").read_text())
        self.assertEqual(author["plugin"]["version"], "0.29.1")
        self.assertEqual(len(author["plugin"]["runtimes"]), 11)
        package = json.loads((self.root / "plugin/package.json").read_text())
        self.assertEqual(package["version"], "0.29.1")
        for workspace in [
            "components",
            "components-r",
            "components-rbcop",
            "components-secrets",
            "components-tsrs",
        ]:
            manifest = tomllib.loads((self.root / workspace / "Cargo.toml").read_text())
            self.assertEqual(manifest["workspace"]["package"]["version"], "0.29.1", workspace)
        shim = tomllib.loads((self.root / "crates/polylint/Cargo.toml").read_text())
        self.assertEqual(shim["package"]["version"], "0.29.1")
        crates = self.root / "components-tsrs/crates"
        for crate in ["polylint-tsrs", "polylint-js-types"]:
            published = tomllib.loads((crates / crate / "Cargo.toml").read_text())
            self.assertEqual(published["package"]["version"], {"workspace": True}, crate)
            self.assertIn(f'\n{crate} = "0.29"\n', (crates / crate / "README.md").read_text())
        for dependencies in [
            tomllib.loads((self.root / "components-tsrs/Cargo.toml").read_text())["workspace"]["dependencies"],
            tomllib.loads((crates / "polylint-js-types/Cargo.toml").read_text())["dependencies"],
        ]:
            self.assertEqual(dependencies["polylint-tsrs"]["version"], "0.29.1")
        hermes = tomllib.loads((self.root / "plugin/.hermes/package/pyproject.toml").read_text())
        self.assertEqual(hermes["project"]["version"], "0.29.1")
        hermes_init = (self.root / "plugin/.hermes/package/src/poly_hermes_plugin/__init__.py").read_text()
        self.assertIn('__version__ = "0.29.1"', hermes_init)
        for manifest in ["package/src/poly_hermes_plugin/plugin.yaml", "plugins/poly/plugin.yaml"]:
            self.assertIn('version: "0.29.1"', (self.root / "plugin/.hermes" / manifest).read_text(), manifest)
        self.assertIn("POLY_VERSION=0.29.1", (self.root / "README.md").read_text())
        installation, cli, baselines = ((self.root / doc).read_text() for doc in DOC_EXAMPLES)
        self.assertIn("version: v0.29.1 # omit for the latest release", installation)
        self.assertIn("poly 0.29.1 (dev build v0.29.1-", installation)
        self.assertIn("poly 0.29.1 (release build v0.29.1, release)", cli)
        self.assertIn('"poly_version": "0.29.1"', cli)
        self.assertIn('"poly_version": "0.29.1"', baselines)
        self.assertEqual(len(package["pi"]["skills"]), 5)
        self.assertEqual(len(package["pi"]["prompts"]), 2)
        registry = json.loads((self.root / "server.json").read_text())
        self.assertEqual(registry["version"], "0.29.1")
        self.assertEqual([entry["version"] for entry in registry["packages"]], ["0.29.1"])
        npm = json.loads((self.root / "npm-package/package.json").read_text())
        self.assertEqual(npm["mcpName"], "io.github.polylint/polylint")
        marketplace = json.loads((self.root / ".claude-plugin/marketplace.json").read_text())
        self.assertEqual(marketplace["plugins"][0]["source"], "./plugin")
        self.assertNotIn("version", marketplace["plugins"][0])

    def test_should_leave_documentation_examples_alone_for_a_pre_release(self) -> None:
        """A release candidate is never the pin the documentation shows."""
        before = [(self.root / doc).read_bytes() for doc in ["README.md", *DOC_EXAMPLES]]
        result = self.run_bump("0.29.1-rc.1")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual([(self.root / doc).read_bytes() for doc in ["README.md", *DOC_EXAMPLES]], before)

    def test_should_fail_when_a_documentation_example_no_longer_matches(self) -> None:
        """An example that changed shape must fail the bump instead of keeping the old version."""
        readme = self.root / "README.md"
        readme.write_text(readme.read_text().replace("POLY_VERSION=", "POLY_RELEASE="))
        result = self.run_bump("0.29.1")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("README.md: pinned-release example not found", result.stdout)

    def test_should_reject_malformed_versions_before_mutating_inputs(self) -> None:
        """A rejected argument must preserve the authoritative core version source."""
        before = (self.root / "Cargo.toml").read_bytes()
        result = self.run_bump("bad-version")
        self.assertEqual(result.returncode, 1)
        self.assertIn("version must be MAJOR.MINOR.PATCH", result.stderr)
        self.assertEqual((self.root / "Cargo.toml").read_bytes(), before)
