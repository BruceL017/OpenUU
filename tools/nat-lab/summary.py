"""Summarize one or more run.py JSONL streams, retaining failed attempts."""
import fileinput
import json
from collections import defaultdict

groups = defaultdict(list)
with fileinput.input() as stream:
    for line in stream:
        row = json.loads(line)
        for name in (row["scenario"], "all"):
            groups[name, row["transport"]].append(row)

print("scenario transport trials echo direct qualified relay")
for (scenario, transport), rows in sorted(groups.items()):
    print(
        scenario,
        transport,
        len(rows),
        sum(r.get("echoes", 0) > 0 for r in rows),
        sum(r["final"] == "direct" for r in rows),
        sum(r["success"] for r in rows),
        sum(r["final"] == "relay" for r in rows),
    )
