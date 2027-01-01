#!/bin/python3 -I
# Copyright © Aptos Foundation
# SPDX-License-Identifier: Apache-2.0
"""Send stock Move arguments to the isolated cell's proof service."""

import json
import socket
import sys

with socket.socket(socket.AF_UNIX) as connection:
    connection.connect("/service/prove.sock")
    connection.sendall(json.dumps(sys.argv[1:]).encode() + b"\n")
    status, output = json.load(connection.makefile("rb"))
    sys.stdout.write(output)
    sys.exit(status)
