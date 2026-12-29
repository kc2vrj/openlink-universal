# AllStar hub nodes

An AllStar system can be a **hub**: a node registered with the AllStar network, with no radio,
that any AllStar node can link to. Every node linked to the hub hears the others, and the hub's
bridge (a cross bridge to DMR, D-STAR, YSF and the rest, or an analog bridge). You can run several
hubs, each with its own node number and its own bridge. For example, one node for a D-STAR
reflector and one for a DMR net.

## Setting one up

1. Get a node number and its password from the AllStar portal. The simplest way: type the
   password in the hub's editor on the AllStar page (*Node password*). The server keeps it in
   `allstar-<NAME>.<time>-<id>.pass` (mode 0600) in `global.data_dir` (or beside the configuration), never in
   `olu.toml`, and never shows it again. Or keep it yourself in a file only
   root can read, e.g. `/etc/olu/secrets/allstar-41001.pass` (mode 0600), and hand it to the
   service as a credential: in a drop-in for `olud.service`, add
   `LoadCredential=allstar-41001:/etc/olu/secrets/allstar-41001.pass`. The daemon then reads it
   from `/run/credentials/olud.service/allstar-41001`.
2. Add the system. On the AllStar page, use **+ New AllStar node** and tick *This node is a hub*.
   Or write it in `olu.toml`:

   ```toml
   [[system]]
   name = "HUB"
   mode = "iax2"
   profile = "allstar"
   node = "41001"
   listen = "0.0.0.0:4569"

   [system.hub]
   passphrase_file = "/run/credentials/olud.service/allstar-41001"
   # register = true          # register with the network (default)
   # verify_ip = true         # refuse callers whose address the network does not list (default)
   # allow = []               # only these nodes may link in (empty: any)
   # deny = ["12345"]         # these nodes never may
   # links = ["2000", "1999@192.0.2.10:4569"]   # keep these linked (NODE@host:port: a private node)
   ```

3. Put the hub in **one** bridge, as a member `"HUB:41001"` (or `"HUB"`) of a `[[cross_bridge]]`
   or `[[analog_bridge]]`. `olud check` refuses a hub in two bridges, and the dashboard warns
   about a hub in none.
4. Open the UDP port in the firewall (`ufw allow 4569/udp`). Any port works: registration tells
   the network which one, and other nodes look it up.

## How it behaves

- **Registration:** every minute the hub sends the network its node number, password and port.
  The AllStar page shows *registered as 41001 at <address>*, or the error. The log notes only
  changes.
- **Stats:** a registered hub also reports to the AllStar stats server
  (`http://stats.allstarlink.org/uhandler`), as app_rpt does with `statpost_url`: every minute
  its linked nodes (T = linked, C = connecting) and counters, and a short report whenever it keys
  or unkeys. That puts it in the network's list of active nodes and shows its links. A hub with
  no radio counts as keyed while anyone talks through it (a linked node or its bridge).
- **Who may link in:** a calling node gives its number. The hub refuses it if it is denied, if it
  is not in a non-empty `allow` list, or if it is already linked through another AllStar system on
  this server (which would loop its audio back to it). With `verify_ip` the hub then looks the
  number up in the network's directory (DNS) and answers only if the call comes from that address.
  A lookup that takes longer than 3 seconds refuses the call; the node retries.
- **Audio:** every 20 ms the hub mixes what each node sent. A node hears everyone but itself, and
  the bridge hears all the nodes. One talker passes through unchanged; several are added together.
- **Link lists:** each linked node is told who else is on the hub (the `L` text, including the
  nodes linked beyond them), and the hub answers key queries. Dashboards on linked nodes show the
  hub's members.
- **Linking out:** `links` are looked up and dialled, and redialled when they drop. On the AllStar
  page an operator can connect any node by number, or disconnect one. A link made there lasts
  until it is disconnected or the hub restarts, unless *Keep linked* is ticked: then it is saved
  in `links` (📌 on the page; *pin*/*unpin* switches a linked node either way). Changing `links`
  does not restart the hub. Disconnecting a kept node also stops keeping it.
- **Saving changes** to a hub restarts only that hub (its nodes relink by themselves). The rest
  of the server carries on.
- **Renaming** a hub (*Rename* on its card, or the editor's *Name*) also renames it in every
  bridge it is a member of.

Not included: a radio interface, voice telemetry and IDs, and DTMF commands from linked nodes.
EchoLink is a system of its own (`docs/echolink.md`).
