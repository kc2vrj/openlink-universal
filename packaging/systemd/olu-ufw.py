#!/usr/bin/env python3
"""Reconcile OpenLink UDP listeners with UFW on an opted-in host."""

import argparse
import ipaddress
import os
import shlex
import socket
import subprocess
import tomllib

UFW = "/usr/sbin/ufw"
TAG = "OpenLink managed listener"
SERVER_MODES = {
    "master", "m17-reflector", "ysf-reflector", "nxdn-reflector",
    "p25-reflector", "dstar-reflector", "iax2", "echolink",
}
ECHOLINK_LISTEN = "0.0.0.0:5198"


def endpoint(value):
    host, separator, port = value.rpartition(":")
    if not separator or not 1 <= int(port) <= 65535:
        raise ValueError("expected an address with a UDP port")
    return host.strip("[]"), int(port)


def listener_rules(config):
    rules = set()
    for system in config.get("system", []):
        mode = system["mode"]
        if mode not in SERVER_MODES | {"openbridge"}:
            continue
        # Port 0 takes any free port for calls out; nothing needs to reach it.
        if (system.get("listen") or "").endswith(":0"):
            continue
        host, port = endpoint(system.get("listen") or (ECHOLINK_LISTEN if mode == "echolink" else ""))
        # An EchoLink system also answers on the next port up (control), on the same address.
        ports = [port, port + 1] if mode == "echolink" else [port]
        bind = ipaddress.ip_address(host)
        if bind.is_loopback:
            continue
        destination = "any" if bind.is_unspecified else str(bind)
        allowed = [ipaddress.ip_network(source, strict=False) for source in system.get("allow", [])]
        if mode == "openbridge":
            target, remote_port = endpoint(system["target"])
            try:
                addresses = socket.getaddrinfo(target, remote_port, type=socket.SOCK_DGRAM)
            except socket.gaierror:
                # Fail closed for this link and retry DNS at the next reconciliation.
                continue
            peers = {ipaddress.ip_address(address[0]) for *_, address in addresses}
            sources = {str(peer) for peer in peers if peer.version == bind.version
                       and (not allowed or any(peer in network for network in allowed))}
        else:
            sources = {str(network.network_address) if network.num_addresses == 1 else str(network)
                       for network in allowed if network.version == bind.version}
            if not allowed:
                sources = {"any"}
        for source in sources:
            for port in ports:
                if source == destination == "any":
                    rules.add(("allow", f"{port}/udp"))
                elif source == "any":
                    rules.add(("allow", "to", destination, "port", str(port), "proto", "udp"))
                else:
                    rules.add(("allow", "from", source, "to", destination, "port", str(port), "proto", "udp"))
    return rules


def ufw(*args, capture=False):
    return subprocess.run(
        [UFW, *args], check=True, text=True, capture_output=capture,
        env={**os.environ, "LC_ALL": "C"},
    ).stdout


def installed_rules():
    manual, managed = set(), set()
    for line in ufw("show", "added", capture=True).splitlines():
        if not line.startswith("ufw allow "):
            continue
        parts = shlex.split(line)[1:]
        owner = manual
        if len(parts) > 2 and parts[-2] == "comment":
            if parts[-1] == TAG:
                owner = managed
            parts = parts[:-2]
        owner.add(tuple(parts))
    return manual, managed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("config")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    with open(args.config, "rb") as config_file:
        wanted = listener_rules(tomllib.load(config_file))
    manual, managed = installed_rules()
    for rule in sorted(wanted - manual - managed):
        if "port" in rule and ("allow", f"{rule[rule.index('port') + 1]}/udp") in manual:
            continue
        if args.dry_run:
            print(shlex.join([UFW, *rule, "comment", TAG]))
        else:
            ufw(*rule, "comment", TAG)
    for rule in sorted(managed - wanted):
        if args.dry_run:
            print(shlex.join([UFW, "--force", "delete", *rule]))
        else:
            ufw("--force", "delete", *rule)


if __name__ == "__main__":
    main()
