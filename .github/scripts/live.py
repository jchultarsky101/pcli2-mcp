"""Exercise the read-only MCP path against a designated Physna test folder."""
import json
import os
import secrets
import subprocess
import time
import urllib.error
import urllib.request

tenant = os.environ["PHYSNA_TEST_TENANT"]
folder = os.environ["PHYSNA_TEST_FOLDER"]
if not tenant or not folder.startswith("/") or not folder.strip("/") or ".." in folder.split("/"):
    raise SystemExit("Set a test tenant and an absolute non-root test folder")


def cli(*args):
    return json.loads(subprocess.check_output(["pcli2", *args, "--format", "json"], timeout=60))


if cli("environment", "get")["name"] != "shared" or cli("tenant", "get")["name"] != tenant:
    raise SystemExit("Unexpected environment or active tenant")

token = secrets.token_hex(32)
port = os.getenv("MCP_TEST_PORT", "49763")


def rpc(method, params):
    payload = json.dumps(dict(jsonrpc="2.0", id=1, method=method, params=params)).encode()
    request = urllib.request.Request(f"http://127.0.0.1:{port}/mcp", payload, headers={
        "Content-Type": "application/json", "Authorization": f"Bearer {token}"})
    with urllib.request.urlopen(request, timeout=60) as response:
        return json.load(response)["result"]


server = subprocess.Popen(["target/release/pcli2-mcp", "serve", "--read-only", "--host",
                           "127.0.0.1", "--port", port, "--log-level", "error"],
                          env=dict(os.environ, MCP_TOKEN=token))
try:
    for _ in range(100):
        if server.poll() is not None:
            raise SystemExit("Test server exited")
        try:
            rpc("initialize", dict(protocolVersion="2025-03-26", capabilities={},
                                   clientInfo=dict(name="smoke", version="1")))
            break
        except urllib.error.URLError:
            time.sleep(0.1)
    else:
        raise SystemExit("Server did not initialize")
    if rpc("ping", {}) != {}:
        raise SystemExit("Unexpected ping result")
    names = {tool["name"] for tool in rpc("tools/list", {})["tools"]}
    if names & {"pcli2_asset_metadata_inference", "pcli2_tenant_metadata_delete",
                "pcli2_tenant_metadata_rename", "pcli2_asset_delete"}:
        raise SystemExit("Mutation available in read-only mode")
    for group, action in [("folder", "get"), ("folder", "list"), ("asset", "list")]:
        name = f"pcli2_{group}_{action}"
        args = dict(tenant=tenant, folder_path=folder)
        flags = ["--tenant", tenant, "--folder-path", folder]
        if group == "asset":
            args["recursive"] = True
            flags.append("--recursive")
        result = rpc("tools/call", dict(name=name, arguments=args))
        if result.get("isError") or json.loads(result["content"][0]["text"]) != cli(group, action, *flags):
            raise SystemExit(f"CLI/MCP mismatch for {name}")
        print(f"{name} passed")
finally:
    server.terminate()
    server.wait(timeout=10)
