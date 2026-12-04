import copy
import json
from pathlib import Path
import tempfile
import unittest
import zipfile

from oracle import DISK_KINDS, POINTS, SPLIT_POINTS, allocation, prepare, sha, split_lengths, verify, verify_space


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

    def test_split_zip_matrix(self):
        with tempfile.TemporaryDirectory() as tmp:
            for kind in ("split-zip", "split-zip64", *DISK_KINDS):
                root = Path(tmp) / kind
                prepare(root, kind)
                manifest = json.loads((root / "manifest.json").read_text())

                def sample(length, allocation_length, free):
                    per_part = allocation(manifest, allocation_length)
                    return {
                        "length": length, "allocated": sum(per_part.values()), "free": free,
                        "parts": {name: {"length": part["length"], "allocated": per_part[name]}
                                  for name, part in manifest["partStates"][str(length)].items()},
                    }

                for cut in (1, 2):
                    old, end, middle = split_lengths(manifest, cut)
                    released = sum(allocation(manifest, old).values()) - sum(allocation(manifest, end).values())
                    measure = {
                        "before": sample(old, old, 0), "afterEof": sample(middle, old, 0),
                        "after": sample(end, end, released), "allocatedReleased": released,
                        "volumeFreeDelta": released, "logicalReleased": old - end,
                    }
                    verify_space(manifest, measure, cut)
                    for field in ("allocatedReleased", "logicalReleased", "volumeFreeDelta"):
                        altered = copy.deepcopy(measure)
                        altered[field] -= 1
                        with self.assertRaises(ValueError):
                            verify_space(manifest, altered, cut)
                    lengths = (old, old, middle, middle, end, end)
                    for point, length in zip(SPLIT_POINTS, lengths):
                        with self.subTest(kind=kind, cut=cut, point=point):
                            committed = point == "CutRecorded"
                            options = (old, middle) if point == "PartTruncated" else (length,)
                            for survived in options:
                                observation = {
                                    "parts": manifest["partStates"][str(survived)],
                                    "files": {m["path"]: m["sha256"] for m in manifest["members"][:cut]},
                                    "state": {
                                        "completed": cut if committed else cut - 1,
                                        "pending": None if committed else "Published",
                                        "index": None if committed else cut - 1,
                                        "recordedLength": end if committed else old, "done": False,
                                    },
                                    "storage": sample(survived, old if point == "PartTruncated" else survived, 0),
                                }
                                verify(manifest, observation, cut, point)
                                corrupt = copy.deepcopy(observation)
                                corrupt["parts"][next(iter(corrupt["parts"]))]["sha256"] = "0" * 64
                                with self.assertRaisesRegex(ValueError, "SHA-256"):
                                    verify(manifest, corrupt, cut, point)
                                corrupt = copy.deepcopy(observation)
                                corrupt["storage"]["parts"][next(iter(corrupt["storage"]["parts"]))]["allocated"] += 1
                                with self.assertRaisesRegex(ValueError, "NTFS allocation"):
                                    verify(manifest, corrupt, cut, point)


if __name__ == "__main__":
    unittest.main()
