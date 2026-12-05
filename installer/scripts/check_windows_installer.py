#!/usr/bin/env python3
import re
from pathlib import Path


script = Path(__file__).resolve().parents[1] / "windows" / "fastlang.iss"
contents = script.read_text(encoding="utf-8")

if re.search(r"\{userprofile\}", contents, re.IGNORECASE):
    raise SystemExit("Use GetEnv('USERPROFILE') in Pascal code, not an Inno userprofile constant.")

config_setup = re.search(
    r"procedure InitializeUserConfig\b(.*?)\nend;",
    contents,
    re.IGNORECASE | re.DOTALL,
)
if not config_setup:
    raise SystemExit("InitializeUserConfig procedure was not found.")

body = config_setup.group(1)
if "GetEnv('USERPROFILE')" not in body:
    raise SystemExit("InitializeUserConfig must resolve USERPROFILE from the environment.")
if len(re.findall(r"if FileExists\(ConfigPath\) then\s+Exit;", body)) < 2:
    raise SystemExit("Existing config files must remain untouched before and after directory creation.")
if not re.search(
    r"SaveStringToFile\(ConfigPath,\s*ConfigContents,\s*False\)",
    body,
):
    raise SystemExit("Config initialization must write only after checking for an existing file.")

if "GetEnv('USERPROFILE')" not in contents:
    raise SystemExit("Rustup fallback must resolve USERPROFILE from the environment.")

print("Windows installer path and config checks passed.")
