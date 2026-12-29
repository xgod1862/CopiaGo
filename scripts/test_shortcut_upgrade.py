"""Offline checks on the distributable workflow, independent of Shortcuts UI."""
from copy import deepcopy
import plistlib
import unittest

import upgrade_file_shortcut as sc
from build_file_shortcut import PREFIX, uid


class CandidateTests(unittest.TestCase):
    def test_identity_and_order(self):
        original = plistlib.loads(sc.BASE.read_bytes())["WFWorkflowActions"]
        actions = sc.build()["WFWorkflowActions"]
        seen, groups = set(), []

        def check(value):
            if isinstance(value, list):
                for entry in value:
                    check(entry)
            if isinstance(value, dict):
                if "OutputUUID" in value:
                    self.assertIn(value["OutputUUID"], seen)
                self.assertNotIn("crossDeviceItemID", value)
                self.assertNotIn("bookmark", value)
                for entry in value.values():
                    check(entry)

        for entry in actions:
            p = sc.params(entry)
            check(p)
            if "UUID" in p:
                self.assertNotIn(p["UUID"], seen)
                seen.add(p["UUID"])
            if "GroupingIdentifier" in p:
                group, mode = p["GroupingIdentifier"], p["WFControlFlowMode"]
                if mode == 0:
                    groups.append(group)
                else:
                    self.assertEqual(groups[-1], group)
                    if mode == 2:
                        groups.pop()
        self.assertEqual(groups, [])
        for i in (3, 33, 38, 46, 50, 52, 59, 63, 66, 71):
            self.assertIn(original[i], actions)

    def test_photos_branch_reports_only_after_the_action_returns(self):
        actions = sc.build()["WFWorkflowActions"]
        ids = {sc.params(a).get("UUID"): i for i, a in enumerate(actions)}
        index = ids[uid("save-to-photos")]
        self.assertEqual(sc.params(actions[index-1])["WFCondition"], 100)
        self.assertEqual(sc.params(actions[index-2])["WFMatchTextPattern"], r"\Aphotos\z")
        self.assertEqual(sc.params(actions[index-3])["WFDictionaryKey"], "destination")
        self.assertEqual(sc.params(actions[index+1])["WFInput"]["Variable"]["Value"]["OutputUUID"],
                         uid("save-to-photos"))
        report = sc.params(actions[index+2])
        self.assertEqual(report["WFHTTPHeaders"], sc.header("X-CopiaGo-Save", "photos"))
        self.assertEqual(sc.params(actions[index+3])["WFControlFlowMode"], 1)
        self.assertEqual(actions[index+4]["WFWorkflowActionIdentifier"], PREFIX + "exit")
        self.assertEqual(sc.params(actions[index+6])["WFControlFlowMode"], 1)
        self.assertEqual(actions[index+7]["WFWorkflowActionIdentifier"], PREFIX + "documentpicker.save")

    def test_folders_and_version(self):
        actions = deepcopy(sc.build()["WFWorkflowActions"])
        downloads, folder = map(sc.params, actions[:2])
        local = downloads["WFFolder"]["fileLocation"]
        self.assertEqual(local["WFFileLocationType"], "LocalStorage")
        self.assertEqual(local["relativeSubpath"], "")
        self.assertEqual(downloads["WFFilePath"], "Downloads")
        self.assertEqual(folder["WFFolder"]["Value"]["OutputUUID"], uid("downloads"))
        self.assertEqual(folder["WFFilePath"], "CopiaGo")
        saves = [sc.params(a) for a in actions if a["WFWorkflowActionIdentifier"] == PREFIX + "documentpicker.save"]
        self.assertEqual(len(saves), 2)
        for save in saves:
            self.assertEqual(save["WFFolder"]["Value"]["OutputUUID"], folder["UUID"])
            self.assertFalse(save["WFSaveFileOverwrite"])
        headers = sc.params(actions[6])["WFHTTPHeaders"]["Value"]["WFDictionaryFieldValueItems"]
        self.assertEqual([(h["WFKey"]["Value"]["string"], h["WFValue"]["Value"]["string"])
                          for h in headers], [("X-CopiaGo-Protocol", "2"),
                                            ("X-CopiaGo-Shortcut-Version", sc.VERSION)])


if __name__ == "__main__":
    unittest.main()
