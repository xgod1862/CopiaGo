"""Generate an unsigned, device-independent CopiaGo workflow. No network access."""
import argparse
import hashlib
from pathlib import Path
import plistlib
import uuid
import zipfile


NAME = "CopiaGo传文件"
PREFIX = "is.workflow.actions."
# Only the app's short-lived ULA endpoints. Legacy ports include 57344..65535.
HOST = r"http://\[f[cd][0-9a-f]{2}:[0-9a-f:]{1,34}\]"
PORT = r"(?:4915[2-9]|491[6-9]\d|49[2-9]\d\d|5\d{4}|6[0-4]\d{3}|65[0-4]\d\d|655[0-2]\d|6553[0-5])"
TOKEN = r"[0-9a-f]{32}"
MANIFEST = rf"\A{HOST}:{PORT}/copiago/v2/{TOKEN}\z"
LEGACY = rf"\A{HOST}:{PORT}/{TOKEN}\z"
# Check both per-item addresses against the manifest host before using either.
ITEM = (rf"\A({HOST}):{PORT}/copiago/v2/{TOKEN}\n"
        rf"\1:{PORT}/{TOKEN}\n\1:{PORT}/{TOKEN}\n"
        r"(?!\.{1,2}\z)[^/\\\x00-\x1f]+\z")


def uid(label):
    return str(uuid.uuid5(uuid.NAMESPACE_URL, "copiago:v2:" + label)).upper()


def output(label, name):
    return {"Type": "ActionOutput", "OutputUUID": uid(label), "OutputName": name}


def variable(name):
    return {"Type": "Variable", "VariableName": name}


def token(ref):
    return {"WFSerializationType": "WFTextTokenAttachment", "Value": ref}


def text(*refs):
    # Adjacent variable tokens are separated by LF. Offsets are UTF-16 units.
    values = {"string": "\n".join("\ufffc" for _ in refs),
              "attachmentsByRange": {f"{{{2*i}, 1}}": ref for i, ref in enumerate(refs)}}
    return {"WFSerializationType": "WFTextTokenString", "Value": values}


def header(key, value):
    def literal(s):
        return {"WFSerializationType": "WFTextTokenString", "Value": {"string": s}}
    return {"WFSerializationType": "WFDictionaryFieldValue",
            "Value": {"WFDictionaryFieldValueItems": [
                {"WFItemType": 0, "WFKey": literal(key), "WFValue": literal(value)}]}}


def build():
    actions = []
    inp = {"Type": "ExtensionInput"}

    def add(action, label=None, **params):
        if label:
            params["UUID"] = uid(label)
        actions.append({"WFWorkflowActionIdentifier": PREFIX + action,
                        "WFWorkflowActionParameters": params})

    def branch(group, mode, ref=None):
        params = {"GroupingIdentifier": uid(group), "WFControlFlowMode": mode}
        if ref:
            params.update(WFCondition=100, WFInput={"Type": "Variable", "Variable": token(ref)})
        add("conditional", group + "-end" if mode == 2 else None, **params)

    def matches(group, pattern, *refs):
        add("text.match", group + "-match", WFMatchTextPattern=pattern,
            WFMatchTextCaseSensitive=True, text=text(*refs))
        branch(group, 0, output(group + "-match", "匹配项"))

    def save(label, ref):
        add("documentpicker.save", label, WFInput=token(ref),
            WFFolder=token(output("folder", "已创建的文件夹")),
            WFAskWhereToSave=False, WFSaveFileOverwrite=False)

    # Same native actions as the original merged shortcut and the tested
    # per-item shortcut. Never copy file-provider bookmarks from an export.
    add("file.createfolder", "folder", WFFilePath="CopiaGo", WFFolder={
        "fileLocation": {"WFFileLocationType": "LocalStorage",
                         "fileProviderDomainID": "com.apple.FileProvider.LocalStorage",
                         "relativeSubpath": "Downloads"},
        "filename": "Downloads", "displayName": "Downloads"})
    branch("input", 0, inp)
    matches("v2", MANIFEST, inp)
    add("downloadurl", "manifest", WFURL=text(inp), ShowHeaders=True,
        WFHTTPHeaders=header("X-CopiaGo-Protocol", "2"))
    add("detect.dictionary", "dict", WFInput=token(output("manifest", "URL的内容")))
    add("getvalueforkey", "items", WFInput=token(output("dict", "字典")), WFDictionaryKey="items")
    add("repeat.each", WFInput=token(output("items", "字典值")),
        GroupingIdentifier=uid("loop"), WFControlFlowMode=0)
    for key, name in [("name", "目标名"), ("download", "下载地址"), ("receipt", "回执地址")]:
        add("getvalueforkey", key, WFInput=token(variable("Repeat Item")), WFDictionaryKey=key)
        add("setvariable", WFVariableName=name, WFInput=token(output(key, "字典值")))
    matches("item", ITEM, inp, variable("下载地址"), variable("回执地址"), variable("目标名"))
    add("downloadurl", "file", WFURL=text(variable("下载地址")))
    add("setitemname", "rename", WFInput=token(output("file", "URL的内容")),
        WFName=text(variable("目标名")))
    save("save", output("rename", "重新命名的项目"))
    branch("saved", 0, output("save", "已保存的文件"))
    add("downloadurl", "report", WFURL=text(variable("回执地址")), ShowHeaders=True,
        WFHTTPHeaders=header("X-CopiaGo-Save", "saved"))
    branch("saved", 1)
    add("exit")
    branch("saved", 2)
    branch("item", 1)
    add("exit")
    branch("item", 2)
    add("repeat.each", "loop-end", GroupingIdentifier=uid("loop"), WFControlFlowMode=2)
    branch("v2", 1)
    matches("v1", LEGACY, inp)
    add("downloadurl", "legacy", WFURL=text(inp))
    save("save-legacy", output("legacy", "URL的内容"))
    branch("v1", 1)
    add("exit")
    branch("v1", 2)
    branch("v2", 2)
    branch("input", 1)
    add("getclipboard", "clipboard")
    add("unzip", "archive", WFArchive=token(output("clipboard", "剪贴板")))
    save("save-archive", output("archive", "提取的归档"))
    branch("input", 2)
    add("exit")
    return {
        "WFWorkflowMinimumClientVersionString": "1106", "WFWorkflowMinimumClientVersion": 1106,
        "WFWorkflowIcon": {"WFWorkflowIconStartColor": 2071128575, "WFWorkflowIconGlyphNumber": 61440},
        "WFWorkflowClientVersion": "5114.0.8.3",
        "WFWorkflowInputContentItemClasses": ["WFStringContentItem", "WFURLContentItem"],
        "WFWorkflowTypes": ["WFWorkflowTypeShowInSearch"], "WFWorkflowImportQuestions": [],
        "WFQuickActionSurfaces": [], "WFWorkflowHasShortcutInputVariables": True,
        "WFWorkflowHasOutputFallback": False, "WFWorkflowActions": actions,
    }


def mac_package(directory, raw):
    root = "CopiaGo-V2-Mac/"
    filename = f"unsigned/{NAME}.shortcut"
    checksum = hashlib.sha256(raw).hexdigest()
    script = Path(__file__).with_name("sign_file_shortcut.command").read_text(encoding="utf-8")
    with zipfile.ZipFile(directory / "CopiaGo-V2-Mac.zip", "x") as archive:
        for path, content, mode in [
            (filename, raw, 0o644),
            ("SHA256SUMS", f"{checksum}  {filename}\n".encode(), 0o644),
            ("Sign.command", script.encode(), 0o755),
        ]:
            info = zipfile.ZipInfo(root + path)
            info.create_system = 3
            info.external_attr = (0o100000 | mode) << 16
            archive.writestr(info, content, compress_type=zipfile.ZIP_DEFLATED)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="new directory for the unsigned file")
    directory = parser.parse_args().output
    directory.mkdir(parents=True, exist_ok=False)
    workflow = build()
    raw = plistlib.dumps(workflow, fmt=plistlib.FMT_BINARY, sort_keys=False)
    if plistlib.loads(raw) != workflow:
        raise ValueError("plist round trip failed")
    (directory / (NAME + ".shortcut")).write_bytes(raw)
    mac_package(directory, raw)
    print(f"Unsigned: {len(workflow['WFWorkflowActions'])} actions, {len(raw)} bytes")
