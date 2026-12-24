#!/usr/bin/env sh
# Serve the Kira portfolio locally.
#   ./serve.sh          -> http://127.0.0.1:8087
#   ./serve.sh 9000     -> http://127.0.0.1:9000
set -e

PORT="${1:-8087}"
DIR="$(cd "$(dirname "$0")" && pwd)"

if ! command -v python3 >/dev/null 2>&1; then
  echo "python3 is required to serve this directory." >&2
  exit 1
fi

echo "Serving $DIR"
echo "  ->  http://127.0.0.1:$PORT/"
echo "Ctrl-C to stop."
exec python3 -m http.server "$PORT" --bind 127.0.0.1 --directory "$DIR"
