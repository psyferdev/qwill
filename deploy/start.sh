#!/bin/sh
# Starts a public Qwill node inside the container (see ../Dockerfile).
set -eu

port="${PORT:-7878}"
url="${PUBLIC_URL:-}"
if [ -z "$url" ] && [ -n "${RAILWAY_PUBLIC_DOMAIN:-}" ]; then
  url="https://${RAILWAY_PUBLIC_DOMAIN}"
fi

set -- devnet --serve --public --data /data --listen 0.0.0.0 --port "$port" --trust-proxy
# Railway's deploy health check sends `Host: healthcheck.railway.app`; the node
# refuses host names it doesn't know (its DNS-rebinding guard), so allow it.
if [ -n "${RAILWAY_ENVIRONMENT_NAME:-}${RAILWAY_PROJECT_ID:-}" ]; then
  set -- "$@" --host healthcheck.railway.app
fi
if [ -n "$url" ]; then
  host="${url#*://}"
  host="${host%%/*}"
  set -- "$@" --public-url "$url" --host "$host"
fi
# Sites allowed to read this node from browsers: Qwillscan always, plus any
# in ALLOW_ORIGIN (comma-separated).
for origin in https://qwillscan.vercel.app $(echo "${ALLOW_ORIGIN:-}" | tr ',' ' '); do
  case " $* " in
    *" --allow-origin $origin "*) ;;
    *) set -- "$@" --allow-origin "$origin" ;;
  esac
done

echo "qwill $*"
exec qwill "$@"
