"""Offline contract tests for the generated Apple workflow."""
import hashlib
import plistlib
import re
from pathlib import Path
import tempfile
import unittest
import zipfile

import build_file_shortcut as sc


class WorkflowTests(unittest.TestCase):
    def test_control_flow_and_references(self):
        workflow = sc.build()
        actions = workflow["WFWorkflowActions"]
        stack, seen = [], set()

        def check(value):
            if isinstance(value, list):
                for entry in value:
                    check(entry)
            if isinstance(value, dict):
                if "OutputUUID" in value:
                    self.assertIn(value["OutputUUID"], seen)
                self.assertNotIn("crossDeviceItemID", value)
                for entry in value.values():
                    check(entry)

        for entry in actions:
            params = entry["WFWorkflowActionParameters"]
            check(params)
            if "GroupingIdentifier" in params:
                group, mode = params["GroupingIdentifier"], params["WFControlFlowMode"]
                if mode == 0:
                    stack.append(group)
                else:
                    self.assertEqual(stack[-1], group)
                    if mode == 2:
                        stack.pop()
            if "UUID" in params:
                self.assertNotIn(params["UUID"], seen)
                seen.add(params["UUID"])
        self.assertEqual(stack, [])
        self.assertEqual(plistlib.loads(plistlib.dumps(workflow)), workflow)

    def test_protocol_and_compatibility(self):
        actions = sc.build()["WFWorkflowActions"]
        by_id = {a["UUID"]: a for a in (row["WFWorkflowActionParameters"] for row in actions)
                 if "UUID" in a}
        manifest = by_id[sc.uid("manifest")]
        self.assertEqual(manifest["WFHTTPHeaders"], sc.header("X-CopiaGo-Protocol", "2"))
        self.assertNotIn("WFHTTPHeaders", by_id[sc.uid("legacy")])
        self.assertEqual(by_id[sc.uid("report")]["WFHTTPHeaders"], sc.header("X-CopiaGo-Save", "saved"))
        self.assertEqual(by_id[sc.uid("report")]["WFURL"], sc.text(sc.variable("回执地址")))
        self.assertEqual(by_id[sc.uid("file")]["WFURL"], sc.text(sc.variable("下载地址")))
        self.assertEqual(by_id[sc.uid("receipt")]["WFInput"], sc.token(sc.variable("Repeat Item")))
        self.assertEqual(by_id[sc.uid("receipt")]["WFDictionaryKey"], "receipt")
        report = next(i for i, a in enumerate(actions)
                      if a["WFWorkflowActionParameters"].get("UUID") == sc.uid("report"))
        before = actions[report - 1]["WFWorkflowActionParameters"]
        after = actions[report + 1]["WFWorkflowActionParameters"]
        self.assertEqual(before["WFControlFlowMode"], 0)
        self.assertEqual(before["WFCondition"], 100)
        self.assertEqual(before["WFInput"]["Variable"], sc.token(sc.output("save", "已保存的文件")))
        self.assertEqual(before["GroupingIdentifier"], after["GroupingIdentifier"])
        self.assertEqual(after["WFControlFlowMode"], 1)
        self.assertEqual(by_id[sc.uid("rename")]["WFInput"], sc.token(sc.output("file", "URL的内容")))
        order = list(by_id)
        self.assertLess(order.index(sc.uid("save")), order.index(sc.uid("report")))
        self.assertLess(order.index(sc.uid("v2-end")), order.index(sc.uid("clipboard")))
        for label in ["save", "save-legacy", "save-archive"]:
            self.assertFalse(by_id[sc.uid(label)]["WFSaveFileOverwrite"])
            self.assertFalse(by_id[sc.uid(label)]["WFAskWhereToSave"])

    def test_only_expected_input_shapes(self):
        # ICU uses \z for an absolute end anchor. Python 3.12 uses \Z.
        manifest, legacy, item = [re.compile(p.replace(r"\z", r"\Z"))
                                  for p in (sc.MANIFEST, sc.LEGACY, sc.ITEM)]
        base = "http://[fd11::2]:49152/"
        url = base + "copiago/v2/" + "a" * 32
        file = base + "b" * 32
        report = base.replace("49152", "65535") + "c" * 32
        self.assertTrue(manifest.fullmatch(url))
        self.assertFalse(legacy.fullmatch(url))
        self.assertTrue(legacy.fullmatch(file))
        self.assertFalse(manifest.fullmatch(file))
        for bad in [url + "\n", url + "?x", url.replace("fd11", "2001"),
                    url.replace("49152", "80"), "https://example.org/"]:
            self.assertFalse(manifest.fullmatch(bad))
        group = "\n".join([url, file, report, "中文 (2).txt"])
        self.assertTrue(item.fullmatch(group))
        for bad in [group.replace(report, report.replace("fd11", "fd12")),
                    group.replace("中文", "../中文"), group.replace("中文 (2).txt", "..")]:
            self.assertFalse(item.fullmatch(bad))

    def test_mac_archive(self):
        raw = plistlib.dumps(sc.build(), fmt=plistlib.FMT_BINARY, sort_keys=False)
        with tempfile.TemporaryDirectory() as tmp:
            sc.mac_package(Path(tmp), raw)
            with zipfile.ZipFile(Path(tmp) / "CopiaGo-V2-Mac.zip") as archive:
                root = "CopiaGo-V2-Mac/"
                self.assertIsNone(archive.testzip())
                self.assertEqual(raw, archive.read(root + "unsigned/" + sc.NAME + ".shortcut"))
                self.assertTrue(archive.getinfo(root + "Sign.command").external_attr >> 16 & 0o111)
                self.assertIn(hashlib.sha256(raw).hexdigest().encode(), archive.read(root + "SHA256SUMS"))


if __name__ == "__main__":
    unittest.main()
