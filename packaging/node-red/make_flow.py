#!/usr/bin/env python3
"""Writes olu-flow.json, an importable Node-RED flow for olud.

Run after changing a node: python3 packaging/node-red/make_flow.py
The flow reads its settings from Node-RED's environment (see docs/integrations.md):
OLU_URL, OLU_TOKEN (readonly, also sent for the events), OLU_CONTROL_TOKEN (operator, only for the
enable/disable injects) and OLU_EVENTS_URL (ws://.../api/v1/events).
"""
import json
import os

TAB = "olu.tab"
nodes = [{"id": TAB, "type": "tab", "label": "OpenLink Universal", "info": "Status, calls and control for olud through its management API. Settings come from environment variables: see docs/integrations.md in the OpenLink repository."}]


def node(id, type, name, x, y, wires=(), **kw):
    n = {"id": "olu." + id, "type": type, "z": TAB, "name": name, "x": x, "y": y, "wires": [["olu." + w for w in out] for out in wires]}
    n.update(kw)
    nodes.append(n)


def fn(id, name, code, x, y, wires=(), outputs=1):
    node(id, "function", name, x, y, wires, func=code, outputs=outputs, timeout=0, noerr=0, initialize="", finalize="", libs=[])


def get(id, label, path, x, y, nxt):
    fn(id, label, f"""msg.method = "GET";
msg.url = env.get("OLU_URL") + "{path}";
msg.headers = {{ Authorization: "Bearer " + env.get("OLU_TOKEN") }};
return msg;""", x, y, [[nxt]])


def http(id, x, y, nxt):
    node(id, "http request", "olud API", x, y, [[nxt]], method="use", ret="obj", paytoqs="ignore", url="", tls="", persist=False, proxy="", insecureHTTPParser=False, authType="", senderr=False, headers=[])


def debug(id, name, x, y):
    node(id, "debug", name, x, y, (), active=False, tosidebar=True, console=False, tostatus=False, complete="payload", targetType="msg", statusVal="", statusType="auto")


def inject(id, name, x, y, nxt, repeat="", once=False, payload="", ptype="date"):
    node(id, "inject", name, x, y, [[nxt]], props=[{"p": "payload"}], repeat=repeat, crontab="", once=once, onceDelay="1", topic="", payload=payload, payloadType=ptype)


# 1. Systems: how many are up, which are not (every 15 s).
inject("poll1", "every 15 s", 130, 80, "get1", repeat="15", once=True)
get("get1", "GET topology", "/api/v1/topology", 310, 80, "http1")
http("http1", 490, 80, "sum1")
fn("sum1", "systems up", """if (msg.statusCode !== 200) {
    node.status({ fill: "red", shape: "ring", text: "HTTP " + msg.statusCode });
    return null;
}
const running = msg.payload.systems.filter((s) => s.enabled);
const down = running.filter((s) => !s.up).map((s) => s.name);
msg.payload = { up: running.length - down.length, running: running.length, down: down };
flow.set("systems", msg.payload);
node.status({ fill: down.length ? "red" : "green", shape: "dot", text: `${msg.payload.up} / ${running.length} up` });
return msg;""", 670, 80, [["dbg1"]])
debug("dbg1", "systems", 850, 80)

# 2. Streams on air (every 15 s).
inject("poll2", "every 15 s", 130, 140, "get2", repeat="15", once=True)
get("get2", "GET calls/active", "/api/v1/calls/active", 320, 140, "http2")
http("http2", 490, 140, "sum2")
fn("sum2", "on air", """if (msg.statusCode !== 200) {
    node.status({ fill: "red", shape: "ring", text: "HTTP " + msg.statusCode });
    return null;
}
msg.payload = msg.payload.map((c) => ({ from: c.src_callsign || c.src, system: c.system, mode: c.protocol, where: c.module || (c.slot ? "TS" + c.slot : "") }));
flow.set("onair", msg.payload);
node.status({ fill: msg.payload.length ? "green" : "grey", shape: "dot", text: msg.payload.length + " on air" });
return msg;""", 670, 140, [["dbg2"]])
debug("dbg2", "on air", 850, 140)

# 3. Live events: calls as they start and end.
nodes.append({"id": "olu.wscfg", "type": "websocket-client", "path": "${OLU_EVENTS_URL}", "tls": "", "wholemsg": "false", "hb": "30", "subprotocol": "", "headers": [{"keyType": "other", "keyValue": "Authorization", "valueType": "env", "valueValue": "Bearer ${OLU_TOKEN}"}]})
node("ws", "websocket in", "olud events", 140, 220, [["ev"]], server="", client="olu.wscfg")
fn("ev", "calls", """const e = JSON.parse(msg.payload);
if (e.kind !== "call_start" && e.kind !== "call_end") return null;
const c = e.data;
msg.topic = e.kind;
msg.payload = {
    event: e.kind === "call_start" ? "start" : "end",
    from: c.src_callsign || c.src,
    to: c.dst_callsign || c.dst,
    system: c.system,
    mode: c.protocol,
    where: c.module || (c.slot ? "TS" + c.slot : ""),
    seconds: c.duration_ms == null ? null : c.duration_ms / 1000,
};
flow.set("lastcall", msg.payload);
node.status({ fill: "green", shape: "dot", text: `${msg.payload.from} ${msg.payload.event} on ${c.system}` });
return msg;""", 330, 220, [["dbg3"]])
debug("dbg3", "calls", 510, 220)

# 4. Control: enable or disable a system (needs an operator token).
CTRL = """msg.method = "PUT";
msg.url = env.get("OLU_URL") + "/api/v1/systems/" + encodeURIComponent(msg.payload.system) + "/enabled";
msg.headers = { Authorization: "Bearer " + env.get("OLU_CONTROL_TOKEN"), "Content-Type": "application/json" };
msg.payload = { enabled: msg.payload.enabled };
return msg;"""
inject("off", "Disable LOCAL2", 140, 300, "put", payload='{"system":"LOCAL2","enabled":false}', ptype="json")
inject("on", "Enable LOCAL2", 140, 340, "put", payload='{"system":"LOCAL2","enabled":true}', ptype="json")
fn("put", "PUT enabled", CTRL, 340, 320, [["http3"]])
http("http3", 510, 320, "res")
fn("res", "result", """if (msg.statusCode === 200) {
    node.status({ fill: "green", shape: "dot", text: (msg.payload.changes || []).join(", ") || "no change" });
} else {
    node.status({ fill: "red", shape: "ring", text: "HTTP " + msg.statusCode + ": " + (msg.payload && msg.payload.error) });
}
return msg;""", 670, 320, [["dbg4"]])
debug("dbg4", "control", 850, 320)

out = os.path.join(os.path.dirname(os.path.abspath(__file__)), "olu-flow.json")
with open(out, "w") as f:
    json.dump(nodes, f, indent=2)
    f.write("\n")
print(f"wrote {out}: {len(nodes)} nodes")
