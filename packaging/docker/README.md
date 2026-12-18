# Container image

```sh
docker build -f packaging/docker/Dockerfile -t olu .          # from the repository root
mkdir -p config/secrets && cp configs/example.toml config/olu.toml   # then edit it
docker run --rm -v "$PWD/config:/etc/olu:ro" olu check --config /etc/olu/olu.toml
docker compose -f packaging/docker/compose.yaml up -d
```

- olud runs as the unprivileged user `olu`, with a read-only root filesystem in the compose file.
  Its state (recent calls, the callsign list, users and the audit log when configured there)
  goes in the `/var/lib/olu` volume: set `global.data_dir = "/var/lib/olu"`.
- The compose file uses host networking: radio protocols use many UDP ports, and peers expect
  replies from the port they sent to. With bridge networking, publish each system's port
  (`-p 62031:62031/udp`, ...) and the API's.
- The health check runs `olud health` against `OLU_HEALTH_URL` (default
  `http://127.0.0.1:8080/api/v1/health`); set it to match `[api] listen`.
- Codec2 (M17) is in the image. The tcd provider (D-STAR, DMR, YSF, NXDN, P25 vocoders) is not:
  build it yourself (`providers/tcd/build.sh`), mount it, and name it in `[codecs] tcd_library`.
- Secrets: mount them under `/etc/olu/secrets` (readable by the container user) and use
  `passphrase_file`, or pass `passphrase_env` variables.
- Saving the configuration from the web UI needs a writable file: mount the config directory
  read-write, or keep `olu.toml` in the state volume and run with `--config /var/lib/olu/olu.toml`.
