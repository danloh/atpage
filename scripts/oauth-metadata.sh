#!/bin/sh
# Writes the OAuth client metadata (oauth-client-metadata.json) into the
# build, for a deployed site. Its URL is the app's OAuth client_id, so it
# must match where the site is served:
#
#   ATPAGE_ORIGIN  scheme + host, e.g. https://danloh.github.io (required)
#   ATPAGE_BASE    path the app is served under, e.g. /atpage ("" at the root)
#
# Without ATPAGE_ORIGIN nothing is written: on 127.0.0.1 (trunk serve) the
# app uses atproto's loopback development client and needs no metadata.
set -eu

[ -n "${ATPAGE_ORIGIN:-}" ] || exit 0
out="${TRUNK_STAGING_DIR:-dist}"

origin="${ATPAGE_ORIGIN%/}"
base="${ATPAGE_BASE:-}"
base="${base%/}"
case "$base" in ""|/*) ;; *) base="/$base" ;; esac
site="$origin$base"

cat > "$out/oauth-client-metadata.json" <<JSON
{
  "client_id": "$site/oauth-client-metadata.json",
  "client_name": "ATPage",
  "client_uri": "$site/",
  "redirect_uris": ["$site/oauth/callback"],
  "scope": "atproto transition:generic",
  "grant_types": ["authorization_code", "refresh_token"],
  "response_types": ["code"],
  "application_type": "web",
  "token_endpoint_auth_method": "none",
  "dpop_bound_access_tokens": true
}
JSON
echo "oauth: wrote client metadata for $site"
