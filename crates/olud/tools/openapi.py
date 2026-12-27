#!/usr/bin/env python3
"""Writes crates/olud/src/openapi.json. Edit the table below, then run this script."""
import json, os

R, O, A, PUB = "readonly", "operator", "admin", "public"
obj = {"type": "object"}
arr = {"type": "array", "items": {"type": "object"}}
text = {"type": "object", "required": ["text"], "properties": {"text": {"type": "string", "description": "The whole configuration file (TOML)."}}}
report = {"$ref": "#/components/schemas/Report"}

# path: [(method, role, summary, request schema or None, response schema, parameters)]
P = {
 "/api/v1/health": [("get", PUB, "Liveness and version.", None, obj, [])],
 "/api/v1/openapi.json": [("get", PUB, "This document.", None, obj, [])],
 "/api/v1/public": [("get", PUB, "Public dashboard: system states (no addresses) and the last 50 calls. 404 unless api.public_dashboard is on or the caller is logged in.", None, obj, [])],
 "/api/v1/auth/login": [("post", PUB, "Log in. Returns a session token and sets the olu_session cookie (HttpOnly, SameSite=Strict). Failed logins are limited per address (429).", {"type": "object", "required": ["user", "password"], "properties": {"user": {"type": "string"}, "password": {"type": "string"}}}, {"type": "object", "properties": {"token": {"type": "string"}, "user": {"type": "string"}, "role": {"$ref": "#/components/schemas/Role"}, "expires_in_secs": {"type": "integer"}}}, [])],
 "/api/v1/auth/logout": [("post", PUB, "End the session.", None, obj, [])],
 "/api/v1/auth/me": [("get", R, "The caller's name and role.", None, obj, [])],
 "/api/v1/auth/password": [("post", R, "Change one's own password (ends the user's sessions).", {"type": "object", "required": ["old", "new"], "properties": {"old": {"type": "string"}, "new": {"type": "string", "minLength": 10}}}, obj, [])],
 "/api/v1/systems": [("get", R, "Every running system: mode, state, counters, peers or linked clients.", None, obj, [])],
 "/api/v1/systems/{name}/enabled": [("put", O, "Enable or disable a system: saved to the configuration file and applied (every system restarts briefly).", {"type": "object", "required": ["enabled"], "properties": {"enabled": {"type": "boolean"}}}, report, ["name"])],
 "/api/v1/lastheard": [("get", R, "The last 200 calls, newest first; duration_ms is null while a call is in progress.", None, arr, [])],
 "/api/v1/calls/active": [("get", R, "Calls in progress.", None, arr, [])],
 "/api/v1/bridges": [("get", R, "Live DMR bridges: each rule with its current activation. Other modes' bridges are in /api/v1/topology.", None, obj, [])],
 "/api/v1/topology": [("get", R, "Systems (with family, enabled, state) and every bridge with its members: the routing graph.", None, obj, [])],
 "/api/v1/codecs": [("get", R, "Codec providers, their profiles and channels, hardware device status, and transcoder load.", None, obj, [])],
 "/api/v1/host": [("get", R, "Process and host figures: CPU, memory, threads, load, network interfaces.", None, obj, [])],
 "/api/v1/logs": [("get", R, "Recent log lines (INFO and above kept, 2000 lines).", None, arr, [("since", "query", "integer", "Only lines after this seq."), ("level", "query", "string", "error, warn or info (default)."), ("limit", "query", "integer", "At most this many (default 500).")])],
 "/api/v1/warnings": [("get", R, "Bridge loops, missing codecs, members that carry nothing, an exposed API, systems in error, settings waiting for a restart.", None, arr, [])],
 "/api/v1/routes/test": [("post", R, "Where a call would go. Sends nothing. DMR uses the live rules; other modes their bridges.", {"type": "object", "required": ["system"], "properties": {"system": {"type": "string"}, "tg": {"type": "integer", "description": "DMR talkgroup."}, "slot": {"type": "integer", "enum": [1, 2]}, "room": {"type": "string", "description": "Module or room; empty for single-room systems."}}}, obj, [])],
 "/api/v1/events": [("get", R, "WebSocket. Messages are JSON {seq, time_unix_ms, kind, data}; kind is hello, call_start, call_end, systems (on change, at most every 2 s), log, config, audit (admins only) or lagged. Browsers authenticate with the session cookie (same origin only); other clients with ?token= or a bearer header.", None, obj, [("token", "query", "string", "Session or API token.")])],
 "/api/v1/config": [
   ("get", A, "The configuration file's text, path, and settings waiting for a restart.", None, obj, []),
   ("put", A, "Replace the configuration: checked, backed up, written atomically and applied; on failure the previous one is restored.", text, report, [])],
 "/api/v1/config/check": [("post", A, "Check a configuration without applying it: errors (422), changes, warnings, restart-required settings.", text, report, [])],
 "/api/v1/config/reload": [("post", O, "Re-read the configuration file and apply it.", None, report, [])],
 "/api/v1/config/backups": [("get", A, "Backups made before each change, newest first.", None, arr, [])],
 "/api/v1/config/backups/{name}": [("get", A, "A backup's text.", None, obj, ["name"])],
 "/api/v1/config/rollback": [("post", A, "Apply a backup (the current file is backed up first).", {"type": "object", "required": ["name"], "properties": {"name": {"type": "string"}}}, report, [])],
 "/api/v1/config/items/{kind}/{name}": [
   ("get", A, "One [[system]] or bridge table as JSON. kind: system, bridge, m17_bridge, ysf_bridge, dstar_bridge, nxdn_bridge, p25_bridge, analog_bridge, cross_bridge.", None, obj, ["kind", "name"]),
   ("put", A, "Add or replace that table (fields as in the configuration file) and apply. Comments elsewhere in the file are kept.", obj, report, ["kind", "name"]),
   ("delete", A, "Remove that table and apply.", None, report, ["kind", "name"])],
 "/api/v1/users": [
   ("get", A, "Users and roles (never hashes).", None, arr, []),
   ("post", A, "Add a user.", {"type": "object", "required": ["name", "role", "password"], "properties": {"name": {"type": "string"}, "role": {"$ref": "#/components/schemas/Role"}, "password": {"type": "string", "minLength": 10}}}, obj, [])],
 "/api/v1/users/{name}": [
   ("patch", A, "Change a user's role or password (the last admin cannot be demoted).", {"type": "object", "properties": {"role": {"$ref": "#/components/schemas/Role"}, "password": {"type": "string", "minLength": 10}}}, obj, ["name"]),
   ("delete", A, "Delete a user (not the last admin).", None, obj, ["name"])],
 "/api/v1/tokens": [
   ("get", A, "API tokens (names and roles).", None, arr, []),
   ("post", A, "Create an API token; the token is returned once.", {"type": "object", "required": ["name", "role"], "properties": {"name": {"type": "string"}, "role": {"$ref": "#/components/schemas/Role"}}}, obj, [])],
 "/api/v1/tokens/{name}": [("delete", A, "Revoke an API token.", None, obj, ["name"])],
 "/api/v1/audit": [("get", A, "Recent audit entries, newest first.", None, arr, [("limit", "query", "integer", "Default 200.")])],
 "/api/v1/echolink": [
   ("get", R, "The EchoLink system: settings (never the password; password_set says whether there is one) and live state (directory login, stations, talker); system is null when there is none.", None, obj, []),
   ("post", A, "Create the EchoLink system (name, callsign, settings, and the write-only password).", obj, report, [])],
 "/api/v1/echolink/{name}": [
   ("put", A, "Change the EchoLink settings; a password sent is kept in a private file, left out it stays as it is.", obj, report, ["name"]),
   ("delete", A, "Remove the EchoLink system.", None, report, ["name"])],
 "/api/v1/echolink/{name}/connect": [("post", A, "Link to a station: target is a node number or callsign; keep also saves it as a permanent link (nodes -L/-R and conferences only; 400 otherwise).", {"type": "object", "required": ["target"], "properties": {"target": {"type": "string"}, "keep": {"type": "boolean"}}}, obj, ["name"])],
 "/api/v1/echolink/{name}/station/{callsign}": [("delete", A, "Disconnect a station (and stop keeping it linked).", None, obj, ["name", "callsign"])],
 "/api/v1/echolink/{name}/keep/{target}": [("delete", A, "Stop keeping a station linked (it stays connected for now).", None, obj, ["name", "target"])],
 "/api/v1/echolink/{name}/directory": [("get", A, "Search the node's station directory (never addresses): q is matched against callsign and description, or a node number prefix; under 2 characters gives no results. Ordered exact, callsign prefix, rest. 503 until the first list arrives.", None, obj, ["name", ("q", "query", "string", "Search text."), ("limit", "query", "integer", "Default 30, at most 100.")])],
 "/api/v1/mcp": [
   ("get", A, "The MCP server's switches, every system and bridge that can be marked editable, and its tokens.", None, obj, []),
   ("put", A, "Switch the MCP server (`enabled`) or changes through it (`editing`), and mark items editable (true) or read-only by their `id`.", {"type": "object", "properties": {"enabled": {"type": "boolean"}, "editing": {"type": "boolean"}, "marks": {"type": "object", "additionalProperties": {"type": "boolean"}}}}, report, [])],
 "/api/v1/mcp/tokens": [("post", A, "A new token for changes through the MCP server; it opens nothing else. Shown once. Remove it with DELETE /api/v1/tokens/{name}.", {"type": "object", "required": ["name"], "properties": {"name": {"type": "string"}}}, obj, [])],
 "/mcp": [("post", PUB, "Model Context Protocol (streamable HTTP, JSON-RPC 2.0). Looking up is open with api.public_dashboard; changes need an MCP token as a bearer token. 404 unless mcp.enabled.", obj, obj, [])],
 "/mcp/{token}": [("post", PUB, "The same, with the MCP token in the address, for clients that cannot send a header.", obj, obj, ["token"])],
 "/metrics": [("get", R, "Prometheus metrics (text). Open when api.metrics_public is on; otherwise a token.", None, {"type": "string"}, [])],
}

paths = {}
for path, ops in P.items():
    paths[path] = {}
    for method, role, summary, req, resp, params in ops:
        op = {"summary": summary.split(". ")[0].rstrip("."), "description": summary + ("" if role == PUB else f" Role: {role}."), "x-olu-role": role,
              "responses": {"200": {"description": "OK", "content": {"text/plain" if path == "/metrics" else "application/json": {"schema": resp}}},
                            "default": {"description": "Error", "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Error"}}}}}}
        ps = []
        for p in params:
            if isinstance(p, str):
                ps.append({"name": p, "in": "path", "required": True, "schema": {"type": "string"}})
            else:
                n, where, t, d = p
                ps.append({"name": n, "in": where, "required": False, "schema": {"type": t}, "description": d})
        if ps:
            op["parameters"] = ps
        if req:
            op["requestBody"] = {"required": True, "content": {"application/json": {"schema": req}}}
        if role != PUB:
            op["security"] = [{"bearer": []}, {"cookie": []}]
        paths[path][method] = op

doc = {
 "openapi": "3.0.3",
 "info": {"title": "OpenLink Universal API", "version": "1",
          "description": "Management API of olud. Without api.users_file it is read-only and unauthenticated. Requests that change something with the session cookie need the header X-OLU-CSRF: 1. Roles: readonly < operator < admin."},
 "paths": paths,
 "components": {
   "securitySchemes": {"bearer": {"type": "http", "scheme": "bearer", "description": "A session token (POST /api/v1/auth/login) or an API token."},
                       "cookie": {"type": "apiKey", "in": "cookie", "name": "olu_session"}},
   "schemas": {
     "Role": {"type": "string", "enum": ["readonly", "operator", "admin"]},
     "Error": {"type": "object", "properties": {"error": {"type": "string"}}},
     "Report": {"type": "object", "properties": {
        "changes": {"type": "array", "items": {"type": "string"}},
        "restart_required": {"type": "array", "items": {"type": "string"}},
        "warnings": {"type": "array", "items": {"type": "string"}},
        "applied": {"type": "boolean"}, "backup": {"type": "string"}}}}}}

out = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src", "openapi.json")
with open(out, "w") as f:
    json.dump(doc, f, indent=1)
    f.write("\n")
