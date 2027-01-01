# Copyright © Aptos Foundation
# SPDX-License-Identifier: Apache-2.0
"""Keep a signal distinct from an explicit exit 128+signal through Bubblewrap."""

import subprocess
import sys

child = subprocess.run(
    [
        "/bin/bash",
        "--noprofile",
        "--norc",
        "-c",
        "trap 'pwd -P > /state/cwd' EXIT; source /state/script",
    ],
    check=False,
)
if child.returncode < 0:
    with open("/state/signal", "w") as marker:
        marker.write(str(-child.returncode))
    sys.exit(128 - child.returncode)
sys.exit(child.returncode)
