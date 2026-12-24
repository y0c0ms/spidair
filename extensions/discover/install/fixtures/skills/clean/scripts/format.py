# Formats one Python file with black when black is installed.
import subprocess
import sys


def main() -> int:
    path = sys.argv[1]
    return subprocess.call(["black", path])


if __name__ == "__main__":
    sys.exit(main())
