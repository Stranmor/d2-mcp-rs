#!/usr/bin/env bash
set -Eeuo pipefail

temporary_directories=()

cleanup_temporary_directories() {
  local path
  for path in "${temporary_directories[@]}"; do
    [[ -n "$path" && -d "$path" ]] || continue
    chmod -R u+w "$path" 2>/dev/null || true
    rm -rf -- "$path"
  done
}

trap cleanup_temporary_directories EXIT

die() {
  printf 'd2-mcp deploy adapter: %s\n' "$*" >&2
  exit 1
}

require_tool() {
  command -v "$1" >/dev/null 2>&1 || die "required tool is unavailable: $1"
}

require_commit() {
  [[ "$1" =~ ^[0-9a-f]{40}$ ]] || die "invalid source commit"
}

require_sha256() {
  [[ "$1" =~ ^[0-9a-f]{64}$ ]] || die "invalid SHA-256"
}

require_source_head() {
  local expected="$1"
  local actual
  actual="$(git rev-parse HEAD)"
  [[ "$actual" == "$expected" ]] || die "source HEAD changed: expected $expected, got $actual"
}

parse_args() {
  commit=""
  release_id=""
  transaction_id=""
  output=""
  archive=""
  archive_sha256=""
  binary_sha256=""
  binary_path=""
  provenance_path=""
  service=""
  mcp_url=""

  while [[ $# -gt 0 ]]; do
    case "$1" in
      --commit) commit="${2:-}"; shift 2 ;;
      --release-id) release_id="${2:-}"; shift 2 ;;
      --transaction-id) transaction_id="${2:-}"; shift 2 ;;
      --output) output="${2:-}"; shift 2 ;;
      --archive) archive="${2:-}"; shift 2 ;;
      --archive-sha256) archive_sha256="${2:-}"; shift 2 ;;
      --binary-sha256) binary_sha256="${2:-}"; shift 2 ;;
      --binary-path) binary_path="${2:-}"; shift 2 ;;
      --provenance-path) provenance_path="${2:-}"; shift 2 ;;
      --service) service="${2:-}"; shift 2 ;;
      --mcp-url) mcp_url="${2:-}"; shift 2 ;;
      *) die "unexpected argument: $1" ;;
    esac
  done

  require_commit "$commit"
  [[ -n "$release_id" ]] || die "release_id is required"
}

build_release() {
  parse_args "$@"
  [[ -n "$output" ]] || die "output path is required"
  require_source_head "$commit"
  for tool in git hs-cargo tar sha256sum awk mktemp; do
    require_tool "$tool"
  done

  local output_dir build_root source_dir package_dir temporary_archive
  output_dir="$(dirname "$output")"
  mkdir -p "$output_dir"
  build_root="$(mktemp -d "$output_dir/.d2-mcp-build.XXXXXX")"
  temporary_directories+=("$build_root")
  source_dir="$build_root/source"
  package_dir="$build_root/package"
  mkdir -p "$source_dir" "$package_dir"

  git archive --format=tar "$commit" | tar -xf - -C "$source_dir"
  find "$source_dir" -exec touch -- {} +

  hs-cargo "$source_dir" --name "d2-mcp-release" -- test --locked >&2
  hs-cargo "$source_dir" --name "d2-mcp-release" -- clippy --all-targets --locked -- -D warnings >&2
  hs-cargo "$source_dir" --name "d2-mcp-release" \
    --out target/release/d2-mcp --out-dir "$package_dir" --normalize \
    -- build --release --locked >&2

  [[ -f "$package_dir/d2-mcp" ]] || die "built binary missing at $package_dir/d2-mcp"
  chmod 0755 "$package_dir/d2-mcp"
  binary_sha256="$(sha256sum "$package_dir/d2-mcp" | awk '{print $1}')"

  cat >"$package_dir/manifest.txt" <<MANIFEST
source_commit=$commit
release_id=$release_id
binary_sha256=$binary_sha256
MANIFEST
  chmod 0644 "$package_dir/manifest.txt"

  temporary_archive="$output.partial"
  tar \
    --sort=name \
    --mtime='UTC 1970-01-01' \
    --owner=0 \
    --group=0 \
    --numeric-owner \
    -cf "$temporary_archive" \
    -C "$package_dir" \
    d2-mcp manifest.txt
  chmod 0644 "$temporary_archive"
  mv -f "$temporary_archive" "$output"

  printf 'archive=%s\n' "$output"
  printf 'archive_sha256=%s\n' "$(sha256sum "$output" | awk '{print $1}')"
  printf 'binary_sha256=%s\n' "$binary_sha256"
}

verify_release() {
  parse_args "$@"
  [[ -f "$archive" && ! -L "$archive" ]] || die "archive is not a regular file"
  require_sha256 "$archive_sha256"
  require_sha256 "$binary_sha256"
  for tool in tar sha256sum awk grep mktemp; do
    require_tool "$tool"
  done

  [[ "$(sha256sum "$archive" | awk '{print $1}')" == "$archive_sha256" ]] \
    || die "archive sha256 mismatch"

  local verify_root
  verify_root="$(mktemp -d "${TMPDIR:-/tmp}/d2-mcp-verify.XXXXXX")"
  temporary_directories+=("$verify_root")
  tar -xf "$archive" -C "$verify_root"

  [[ -x "$verify_root/d2-mcp" ]] || die "d2-mcp binary missing or not executable"
  [[ "$(sha256sum "$verify_root/d2-mcp" | awk '{print $1}')" == "$binary_sha256" ]] \
    || die "binary sha256 mismatch"
  grep -Fx "source_commit=$commit" "$verify_root/manifest.txt" >/dev/null \
    || die "manifest source_commit mismatch"
  grep -Fx "release_id=$release_id" "$verify_root/manifest.txt" >/dev/null \
    || die "manifest release_id mismatch"
  grep -Fx "binary_sha256=$binary_sha256" "$verify_root/manifest.txt" >/dev/null \
    || die "manifest binary_sha256 mismatch"

  if command -v ldd >/dev/null 2>&1; then
    if ldd "$verify_root/d2-mcp" 2>&1 | grep -q "not found"; then
      die "d2-mcp binary has unresolved shared library dependencies"
    fi
  fi
}

apply_release() {
  parse_args "$@"
  [[ "$transaction_id" =~ ^[0-9a-f]{32}$ ]] || die "invalid transaction id"
  [[ -n "$binary_path" && -n "$provenance_path" && -n "$service" && -n "$mcp_url" ]] \
    || die "apply target vars are required"
  for tool in curl flock install sha256sum systemctl tar awk grep mktemp; do
    require_tool "$tool"
  done

  (
    verify_release \
      --commit "$commit" \
      --release-id "$release_id" \
      --archive "$archive" \
      --archive-sha256 "$archive_sha256" \
      --binary-sha256 "$binary_sha256"
  )
  require_source_head "$commit"

  local state_root tx_dir lock_path stage_dir
  state_root="${HOME}/.local/state/d2-mcp-deploy"
  tx_dir="$state_root/transactions/$transaction_id"
  lock_path="$state_root/deploy.lock"
  mkdir -p "$state_root/transactions" "$tx_dir"
  exec 9>"$lock_path"
  flock -x 9

  verify_live() {
    systemctl --user is-active --quiet "$service" || return 1
    [[ "$(sha256sum "$binary_path" | awk '{print $1}')" == "$binary_sha256" ]] || return 1
    local resp
    resp="$(curl -sS --max-time 3 -X POST "$mcp_url" \
      -H 'Content-Type: application/json' \
      -H 'Accept: application/json, text/event-stream' \
      -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"deploy-verify","version":"0.1"}}}' 2>/dev/null || true)"
    [[ "$resp" == *'"name":"d2-mcp"'* ]]
  }

  restore_previous() {
    set +e
    if [[ -f "$tx_dir/previous.d2-mcp" ]]; then
      install -m 0755 "$tx_dir/previous.d2-mcp" "${binary_path}.rollback.$$"
      mv -f "${binary_path}.rollback.$$" "$binary_path"
    fi
    if [[ -f "$tx_dir/previous.provenance.json" ]]; then
      install -m 0644 "$tx_dir/previous.provenance.json" "${provenance_path}.rollback.$$"
      mv -f "${provenance_path}.rollback.$$" "$provenance_path"
    fi
    systemctl --user restart "$service"
    printf 'rolled-back\n' >"$tx_dir/status"
  }

  local status
  status="$(cat "$tx_dir/status" 2>/dev/null || true)"
  if [[ "$status" == "rolled-back" ]]; then
    die "transaction already rolled back"
  fi
  if [[ "$status" == "finalized" ]]; then
    verify_live || die "finalized transaction no longer matches live service"
    exit 0
  fi

  if [[ -f "$binary_path" && ! -f "$tx_dir/previous.d2-mcp" ]]; then
    cp -a "$binary_path" "$tx_dir/previous.d2-mcp"
  fi
  if [[ -f "$provenance_path" && ! -f "$tx_dir/previous.provenance.json" ]]; then
    cp -a "$provenance_path" "$tx_dir/previous.provenance.json"
  fi

  stage_dir="$(mktemp -d "${TMPDIR:-/tmp}/d2-mcp-apply.XXXXXX")"
  temporary_directories+=("$stage_dir")
  tar -xf "$archive" -C "$stage_dir"
  [[ "$(sha256sum "$stage_dir/d2-mcp" | awk '{print $1}')" == "$binary_sha256" ]] \
    || die "staged binary hash mismatch"

  local cutover_started=1
  trap 'code=$?; if [[ ${cutover_started:-0} -eq 1 ]]; then restore_previous; fi; cleanup_temporary_directories; exit "$code"' ERR

  install -d -m 0755 "$(dirname "$binary_path")"
  install -m 0755 "$stage_dir/d2-mcp" "${binary_path}.new.$$"
  mv -f "${binary_path}.new.$$" "$binary_path"

  cat >"${provenance_path}.new.$$" <<PROV
{
  "schema_version": 1,
  "generation": "d2-mcp-20168dbcf74c",
  "binary_name": "d2-mcp",
  "binary_sha256": "$binary_sha256",
  "source_repository": "/home/stranmor/Documents/project/_mycelium/d2-mcp",
  "source_rev": "$commit",
  "release_id": "$release_id",
  "build_lane": "home-server via hs-cargo -- build --release --locked --normalize",
  "created_at_utc": "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
}
PROV
  chmod 0644 "${provenance_path}.new.$$"
  mv -f "${provenance_path}.new.$$" "$provenance_path"

  systemctl --user restart "$service"

  for _ in $(seq 1 20); do
    if verify_live; then
      cutover_started=0
      trap cleanup_temporary_directories EXIT
      printf 'finalized\n' >"$tx_dir/status"
      exit 0
    fi
    sleep 1
  done

  die "candidate did not become healthy on $mcp_url"
}

main() {
  require_tool git
  local command_name="${1:-}"
  [[ -n "$command_name" ]] || die "command is required"
  shift
  case "$command_name" in
    build) build_release "$@" ;;
    verify) verify_release "$@" ;;
    apply) apply_release "$@" ;;
    *) die "unknown command: $command_name" ;;
  esac
}

main "$@"
