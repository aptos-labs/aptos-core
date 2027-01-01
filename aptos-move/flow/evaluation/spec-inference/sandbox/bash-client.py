#!/usr/bin/python3 -I
# Copyright © Aptos Foundation
# SPDX-License-Identifier: Apache-2.0
"""Forward native Bash output without putting source in a process argument."""

import json
import socket
import sys

ticket = sys.argv[1]
with socket.socket(socket.AF_UNIX) as connection:
    connection.connect("/opt/bash.sock")
    connection.sendall(json.dumps({"ticket": ticket}).encode() + b"\n")
    with connection.makefile("rb") as stream:
        while line := stream.readline():
            size = int(line)
            if size <= 0:
                cwd, signal = json.loads(stream.readline())
                if signal:
                    with open("/tmp/" + ticket + ".sig", "x") as marker:
                        marker.write(str(signal))
                with open("/tmp/" + ticket, "x") as state:
                    state.write(cwd)
                sys.exit(-size)
            sys.stdout.buffer.write(stream.read(size))
            sys.stdout.buffer.flush()
sys.exit(125)
