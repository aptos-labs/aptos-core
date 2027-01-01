#!/usr/bin/python3 -I
# Copyright © Aptos Foundation
# SPDX-License-Identifier: Apache-2.0
"""Transport stdout and exit status through the pinned CLI's native Bash tool."""

import base64
import socket
import sys

with socket.socket(socket.AF_UNIX) as connection:
    connection.connect("/opt/bash.sock")
    connection.sendall(base64.b64decode(sys.argv[1], validate=True) + b"\n")
    with connection.makefile("rb") as stream:
        while line := stream.readline():
            size = int(line)
            if size <= 0:
                sys.exit(-size)
            sys.stdout.buffer.write(stream.read(size))
            sys.stdout.buffer.flush()
sys.exit(125)
