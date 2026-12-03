import copy
import json
from pathlib import Path
import tempfile
import unittest
import zipfile

from oracle import POINTS, prepare, sha, verify


class ColdBootEvidence(unittest.TestCase):
    def test_matrix_and_corruption(self):
        with tempfile.TemporaryDirectory() as tmp:
            for kind in ("zip", "zip64"):
                root = Path(tmp) / kind
                prepare(root, kind)
                manifest = json.loads((root / "manifest.json").read_text())
                data = (root / "source.zip").read_bytes()
                with zipfile.ZipFile(root / "source.zip") as z:
                    order = list(reversed(z.infolist()))
                    offsets = [len(data)] + [i.header_offset for i in order]
                    files = {}
                    for cut, item in enumerate(order, start=1):
                        files[item.filename] = sha(z.read(item))
                        for point in POINTS:
                            committed = point == "CutRecorded"
                            index = cut if committed else cut - 1
                            before, after = offsets[cut-1:cut+1]
                            lengths = {
                                "Published": [before], "BeforeTruncate": [before],
                                "Truncated": [before, after], "CutSynced": [after],
                                "CutRecorded": [after],
                            }
                            for length in lengths[point]:
                                observation = {
                                    "archive": {"length": length, "sha256": sha(data[:length])},
                                    "files": files.copy(),
                                    "state": {"completed": index, "index": None if committed else index,
                                              "pending": None if committed else "Published",
                                              "recordedLength": offsets[index], "done": False},
                                }
                                with self.subTest(kind=kind, cut=cut, point=point, length=length):
                                    verify(manifest, observation, cut, point)
                                    for key, changes in [
                                        ("files", {item.filename: "0"*64}),
                                        ("archive", {"sha256": "0"*64}),
                                        ("state", {"recordedLength": -1}),
                                    ]:
                                        bad = copy.deepcopy(observation)
                                        bad[key].update(changes)
                                        with self.assertRaises(ValueError):
                                            verify(manifest, bad, cut, point)
                                    bad = copy.deepcopy(observation)
                                    del bad["files"][item.filename]
                                    with self.assertRaises(ValueError):
                                        verify(manifest, bad, cut, point)
                    observation["state"]["done"] = True
                    verify(manifest, observation, 2, "Finished")


if __name__ == "__main__":
    unittest.main()
