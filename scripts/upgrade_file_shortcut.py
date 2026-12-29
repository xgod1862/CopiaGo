"""Upgrade the verified 76-action V2 export. No Apple account or network required."""
from hashlib import sha256
from pathlib import Path
import argparse
import plistlib

from build_file_shortcut import NAME, PREFIX, header, output, token, uid


BASE = Path(__file__).resolve().parents[1] / "shortcut" / "base-v2.plist"
BASE_SHA256 = "d3b34ca661faa336335136d4c13883131e7c4581d745ed33a5aca3553619fddb"
VERSION = "1.1.0"


def action(name, label=None, **parameters):
    if label:
        parameters["UUID"] = uid(label)
    return {"WFWorkflowActionIdentifier": PREFIX + name,
            "WFWorkflowActionParameters": parameters}


def params(entry):
    return entry["WFWorkflowActionParameters"]


def build():
    # The pinned export contains no device bookmarks. Its guards for malformed
    # inputs, filenames, and paired endpoints must survive future upgrades.
    original = BASE.read_bytes()
    if sha256(original).hexdigest() != BASE_SHA256:
        raise ValueError("Unexpected workflow. Review the export before upgrading it.")
    workflow = plistlib.loads(original)
    actions = workflow["WFWorkflowActions"]
    folder = params(actions[0])
    root = {"fileLocation": {"fileProviderDomainID": "com.apple.FileProvider.LocalStorage",
                             "relativeSubpath": "", "WFFileLocationType": "LocalStorage"},
            "filename": "On My iPhone", "displayName": "On My iPhone"}
    downloads = action("file.createfolder", "downloads", WFFilePath="Downloads", WFFolder=root)
    # Follow action outputs, never an absolute path from the authoring phone.
    folder["WFFolder"] = token(output("downloads", "已创建的文件夹"))
    headers = params(actions[5])["WFHTTPHeaders"]["Value"]["WFDictionaryFieldValueItems"]
    headers.extend(header("X-CopiaGo-Shortcut-Version", VERSION)["Value"]["WFDictionaryFieldValueItems"])
    actions.insert(0, downloads)
    return workflow


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="new directory for the unsigned candidate")
    directory = parser.parse_args().output
    candidate = build()
    directory.mkdir(parents=True, exist_ok=False)
    path = directory / (NAME + ".shortcut")
    raw = plistlib.dumps(candidate, fmt=plistlib.FMT_BINARY, sort_keys=False)
    if plistlib.loads(raw) != candidate:
        raise ValueError("plist round trip failed")
    path.write_bytes(raw)
    print(f"Unsigned version {VERSION}: {len(candidate['WFWorkflowActions'])} actions, {path}")
