"""Upgrade the verified 76-action V2 export. No Apple account or network required."""
from hashlib import sha256
from pathlib import Path
import argparse
import plistlib

from build_file_shortcut import NAME, PREFIX, header, output, text, token, uid, variable


BASE = Path(__file__).resolve().parents[1] / "shortcut" / "base-v2.plist"
BASE_SHA256 = "d3b34ca661faa336335136d4c13883131e7c4581d745ed33a5aca3553619fddb"
VERSION = "1.2.0"


def action(name, label=None, **parameters):
    if label:
        parameters["UUID"] = uid(label)
    return {"WFWorkflowActionIdentifier": PREFIX + name,
            "WFWorkflowActionParameters": parameters}


def params(entry):
    return entry["WFWorkflowActionParameters"]


def branch(label, mode, ref=None):
    p = {"GroupingIdentifier": uid(label), "WFControlFlowMode": mode}
    if ref is not None:
        p.update(WFCondition=100, WFInput={"Type": "Variable", "Variable": token(ref)})
    return action("conditional", label + "-end" if mode == 2 else None, **p)


def photos_route(actions):
    # Old Windows versions do not declare a destination. Only an explicit,
    # case-sensitive match may write to Photos. The album picker stays at its
    # native default, without a device-specific album reference.
    save = params(actions[50])
    report = params(actions[52])
    return [
        action("getvalueforkey", "destination", WFInput=token(variable("Repeat Item")),
               WFDictionaryKey="destination"),
        action("text.match", "photo-target", WFMatchTextPattern=r"\Aphotos\z",
               WFMatchTextCaseSensitive=True, text=text(output("destination", "字典值"))),
        branch("to-photos", 0, output("photo-target", "匹配项")),
        action("savetocameraroll", "save-to-photos", WFInput=save["WFInput"]),
        branch("photo-saved", 0, output("save-to-photos", "已存储的照片媒体")),
        action("downloadurl", "photo-report", WFURL=report["WFURL"], WFHTTPMethod="GET",
               ShowHeaders=True, WFHTTPHeaders=header("X-CopiaGo-Save", "photos")),
        branch("photo-saved", 1),
        # No output is inconclusive. Never manufacture a success or retry.
        action("exit"),
        branch("photo-saved", 2),
        branch("to-photos", 1),
        *actions[50:56],
        branch("to-photos", 2),
    ]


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
    actions[50:56] = photos_route(actions)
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
