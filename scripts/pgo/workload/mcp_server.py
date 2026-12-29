"""Minimal stdio MCP server with a catalog of similar tools."""

import json
import sys

TOOLS = [
    {
        "name": f"lookup_{n}",
        "description": f"Inventory lookup {n}: return synthetic records from shelf {n} for one key.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "key": {"type": "string", "description": "Record key"},
                "limit": {"type": "integer"},
            },
            "required": ["key"],
        },
    }
    for n in range(32)
]

for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method, params = request["method"], request.get("params") or {}
    if method == "initialize":
        result = {
            "protocolVersion": params["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fixture", "version": "1"},
        }
    elif method == "tools/list":
        result = {"tools": TOOLS}
    elif method == "tools/call":
        rows = [
            {
                "shelf": params["name"],
                "row": n,
                "value": f"value-{params['arguments']['key']}",
            }
            for n in range(40)
        ]
        result = {"content": [{"type": "text", "text": json.dumps(rows)}]}
    else:
        result = {}
    print(
        json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}),
        flush=True,
    )
