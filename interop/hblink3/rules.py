BRIDGES = {
    'INTEROP': [
        {'SYSTEM': 'PEER-H',   'TS': 2, 'TGID': 3100, 'ACTIVE': True, 'TIMEOUT': 2, 'TO_TYPE': 'NONE', 'ON': [], 'OFF': [], 'RESET': []},
        {'SYSTEM': 'MASTER-H', 'TS': 1, 'TGID': 9,    'ACTIVE': True, 'TIMEOUT': 2, 'TO_TYPE': 'NONE', 'ON': [], 'OFF': [], 'RESET': []},
        {'SYSTEM': 'OBP-H',    'TS': 1, 'TGID': 3100, 'ACTIVE': True, 'TIMEOUT': 2, 'TO_TYPE': 'NONE', 'ON': [], 'OFF': [], 'RESET': []},
    ],
    # Scenario 3: what OLU sends over OpenBridge on TG 4002 must come out on MASTER-H TS2 TG 4003.
    'FROM-OLU-OBP': [
        {'SYSTEM': 'OBP-H',    'TS': 1, 'TGID': 4002, 'ACTIVE': True, 'TIMEOUT': 2, 'TO_TYPE': 'NONE', 'ON': [], 'OFF': [], 'RESET': []},
        {'SYSTEM': 'MASTER-H', 'TS': 2, 'TGID': 4003, 'ACTIVE': True, 'TIMEOUT': 2, 'TO_TYPE': 'NONE', 'ON': [], 'OFF': [], 'RESET': []},
    ],
}
UNIT = []
