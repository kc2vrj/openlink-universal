# The MCP server

olud can answer the [Model Context Protocol](https://modelcontextprotocol.io) at `/mcp` on its web
address (streamable HTTP), so a program that speaks it can look up talkgroups and radio
settings, and make the changes you allow. It is off until you switch it on, on the **Admin > MCP**
page or in the configuration:

```toml
[mcp]
enabled = true    # look things up
editing = false   # let token holders make changes
editable = ["bridge/Club net", "system/M17-REFLECTOR"]
```

These settings apply at once; nothing restarts.

The **MCP guide** page explains it to visitors; opening `/mcp` in a browser leads there.

## Looking things up

With `api.public_dashboard`, no login is needed; otherwise a token is.

| Tool | Answers |
|---|---|
| `server_info` | the DMR systems, how much is set up, whether this connection may edit |
| `find_talkgroups` | talkgroups by name or number: system, slot, always on or on demand (what turns it on and off, and after how long), linked networks and modes |
| `radio_settings` | contacts, receive group list and channels to program for the talkgroups given |
| `list_reflectors` | the server's own reflectors: modules or talkgroup, UDP port, stations connected |
| `list_stations` | who is connected now to the DMR masters (callsign, DMR ID) and reflectors (callsign, module), and for how many minutes; or to the one named |
| `list_systems`, `list_bridges` | every system and bridge, and which are editable |

Addresses are taken out of every answer. Passwords, users, tokens and the configuration file are
never available.

## Making changes

A change needs all three:

1. **an access token** made on the MCP page. It opens nothing but the MCP server, can be cancelled
   there at any time, and names itself in the audit log (`mcp:NAME`). Other API tokens and logins
   only look things up here;
2. **Allow MCP editing** switched on (`editing`);
3. **Editable** ticked for what is changed. What is added through the MCP server is ticked for you.

Tools: `save_talkgroup`, `save_bridge`, `save_reflector`, `add_dstar_link`, `change_dstar_module`,
`save_openbridge`, `save_ipsc`, `save_allstar`, `save_echolink`, `connect_node`, `set_enabled`,
`rename_system` and `remove`.

The check is made on the configuration that would result, so a read-only talkgroup is not reached
another way either: joining it to something new, putting an editable bridge on its slot and
talkgroup, or removing a system that is in it are all refused. A talkgroup includes the cross bridge
that joins it to other modes. A new bridge may use any system, marked or not. Each change is
validated, the file is backed up, and only what changes restarts.

DMR masters, logins to other DMR networks, `[global]`, `[api]`, `[codecs]` and `[mcp]` are changed
only on the admin site.

## Connecting

Give the client the address `https://YOUR-SERVER/mcp`. For changes also have it send the token as a
header, `Authorization: Bearer TOKEN`. For one that takes only an address, use
`https://YOUR-SERVER/mcp/TOKEN`: treat that address like a password, and note that a reverse proxy
in front may write it to its access log.
