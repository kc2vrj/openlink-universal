# Soak test

Records a running olud's metrics every 5 minutes and reports on them: memory growth (swap included), CPU,
threads and open files, restarts, systems down, dropped packets and codec errors.

```sh
olud user token soak --role readonly --config /etc/olu/olu.toml   # or make it in the web UI
# save the token in /etc/olu/secrets/soak.token (mode 0600)
install -Dm755 olu-soak.py /usr/local/lib/olu/olu-soak.py
install -m644 olu-soak.service olu-soak.timer /etc/systemd/system/
# set the API address in olu-soak.service if it is not 127.0.0.1:8080
systemctl daemon-reload && systemctl enable --now olu-soak.timer
python3 /usr/local/lib/olu/olu-soak.py report        # at any time
```

Samples go to `/var/log/olu-soak.csv`. Memory growth is fitted over the samples after each
run's first hour (the first hour includes loading lists and filling caches).
