#!/usr/bin/env python3
"""Writes Adesh.tmLanguage from the VS Code grammar. Run it after that grammar changes."""

import json
import plistlib
from pathlib import Path

root = Path(__file__).resolve().parent.parent
grammar = json.loads((root / "als-vscode/syntaxes/adesh.tmLanguage.json").read_text(encoding="utf-8"))
grammar.pop("$schema", None)
grammar["fileTypes"] = ["adesh", "vy"]
grammar["uuid"] = "6f0f4d0a-2c0e-4f57-9a3e-1d5b7c9a8e21"
(root / "als-sublime/Adesh.tmLanguage").write_bytes(plistlib.dumps(grammar))
