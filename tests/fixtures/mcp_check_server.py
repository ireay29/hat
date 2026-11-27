"""A local MCP fixture. Its transcript contains method names only."""
import json
import os
import pathlib
import sys
import time

mode = sys.argv[1]
pathlib.Path("server.pid").write_text(str(os.getpid()))
for line in sys.stdin:
    request = json.loads(line)
    method = request["method"]
    with open("server.methods", "a") as log:
        print(method, file=log)
    if mode == "hang":
        time.sleep(60)
    if method == "initialize":
        result = {
            "protocolVersion": request["params"]["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fixture", "version": "1"},
        }
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        if mode == "error":
            print(json.dumps({"jsonrpc": "2.0", "id": request["id"],
                              "error": {"code": -32042, "message": os.environ["DOCS_TOKEN"]}}), flush=True)
            continue
        tool = {"name": "lookup", "inputSchema": {"type": "object"}}
        result = {"tools": [tool]}
        if "cursor" not in request["params"]:
            result["nextCursor"] = "second"
        else:
            tool["name"] = os.environ["DOCS_TOKEN"]
    else:
        raise SystemExit(1)
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
