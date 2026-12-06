"""Render a Claude Desktop or Cursor mcpServers entry with resolved local paths."""
import argparse
import json
from pathlib import Path
import shutil
import sys

parser = argparse.ArgumentParser(description=__doc__)
dest = parser.add_mutually_exclusive_group(required=True)
dest.add_argument("--db",type=Path)
dest.add_argument("--url",help="http://127.0.0.1:PORT/mcp (inherit ONTOBASE_MCP_TOKEN)")
parser.add_argument("--cli",default="ontobase")
parser.add_argument("--tenant",type=int,default=1)
args = parser.parse_args()
flags = [str(Path(__file__).with_name("bridge.py").resolve())]
if args.db:
    cli = shutil.which(args.cli)
    if not cli:
        parser.error("set --cli to the installed executable")
    flags += ["--cli",str(Path(cli).resolve()),"--db",str(args.db.resolve()),"--tenant",str(args.tenant)]
else:
    flags += ["--url",args.url]
print(json.dumps({"mcpServers":{"ontobase":{"command":sys.executable,"args":flags}}},indent=2))
