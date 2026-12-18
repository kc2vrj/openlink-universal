# HBlink3 rules for the cross-mode DMR test: MASTER-X repeats among its own peers; no bridging.
BRIDGES = {
    'XCODE': [
        {'SYSTEM': 'MASTER-X', 'TS': 1, 'TGID': 9, 'ACTIVE': True, 'TIMEOUT': 2, 'TO_TYPE': 'NONE', 'ON': [], 'OFF': [], 'RESET': []},
    ],
}
UNIT = []
