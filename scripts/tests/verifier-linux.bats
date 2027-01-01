#!/usr/bin/env bats

# Exercise native selection and staging on the macOS script-test host. Only
# Cargo and the Linux toolchain are simulated. The checksum covers real bytes.
setup() {
  bats_require_minimum_version 1.5.0
  root="$BATS_TEST_DIRNAME/../.."
  mkdir "$BATS_TEST_TMPDIR/working dir"
  cd "$BATS_TEST_TMPDIR/working dir"
  mkdir scripts tools "custom target"
  cp "$root/scripts/"{stage-verifier,nextest}.sh scripts/
  ln -s cargo tools/cargo-nextest
  ln -s "$root/node_modules/.bin/jq" tools/jq
  export PATH="$PWD/tools:/usr/bin:/bin"
  export RELEASE_TAG=v0.4.7-rc.2 VERIFIER_DIST="$PWD/release files"
  export HOST_ARCH=x86_64 ELF_MACHINE="Advanced Micro Devices X86-64"
  unset CODE_REQUIREMENT SIGNING_IDENTITY ELF_CLASS SHARED_LIBRARY ADD_RUNPATH INTERPRETER FAIL

  cat > tools/uname <<'SH'
#!/bin/bash
case "$1" in
  -s) echo Linux ;;
  -m) echo "$HOST_ARCH" ;;
  *) exit 2 ;;
esac
SH
  cat > tools/cargo <<'SH'
#!/bin/bash
set -eu
case "$1" in
  build)
    echo "$*" >> calls
    printf 'raw-%s' "$HOST_ARCH" > "custom target/bruk-verify"
    chmod +x "custom target/bruk-verify"
    jq -cn --arg exe "$PWD/custom target/bruk-verify" \
      '{reason:"compiler-artifact",target:{name:"bruk-verify"},executable:$exe}'
    ;;
  nextest)
    echo "$* ${BRUK_VERIFY_BIN##*/}" >> calls
    [[ -x "$BRUK_VERIFY_BIN" && "$(cat "$BRUK_VERIFY_BIN")" == "raw-$HOST_ARCH-stripped" ]]
    case "${FAIL:-}" in
      tests) exit 17 ;;
      changed) printf 'changed' >> "$BRUK_VERIFY_BIN" ;;
    esac
    ;;
  *) exit 2 ;;
esac
SH
  cat > tools/strip <<'SH'
#!/bin/bash
set -eu
[[ "$1" == --strip-debug ]]
printf '%s' -stripped >> "$2"
SH
  cat > tools/readelf <<'SH'
#!/bin/bash
set -eu
[[ "$1" == -Whld && -f "$2" ]]
echo "  Class:                             ${ELF_CLASS:-ELF64}"
echo "  Machine:                           $ELF_MACHINE"
case "$HOST_ARCH" in
  x86_64) loader=/lib64/ld-linux-x86-64.so.2 ;;
  aarch64) loader=/lib/ld-linux-aarch64.so.1 ;;
esac
if [[ -n "${INTERPRETER-$loader}" ]]; then
  echo "      [Requesting program interpreter: ${INTERPRETER-$loader}]"
fi
echo " 0x0000000000000001 (NEEDED)             Shared library: [libgcc_s.so.1]"
echo " 0x0000000000000001 (NEEDED)             Shared library: [${SHARED_LIBRARY:-libc.so.6}]"
if [[ -n "${ADD_RUNPATH:-}" ]]; then echo " (RUNPATH)  Library runpath: [/work/build]"; fi
SH
  if ! command -v sha256sum >/dev/null; then
    printf '%s\n' '#!/bin/bash' 'exec shasum -a 256 "$@"' > tools/sha256sum
    chmod +x tools/sha256sum
  fi
  chmod +x tools/{uname,cargo,strip,readelf}
}

download() {
  local name="bruk-verify-$RELEASE_TAG-linux-$1"
  run bash scripts/stage-verifier.sh
  echo "$output"
  [[ $status -eq 0 ]]
  cat > expected <<EOF
build --locked --offline --release --target $HOST_ARCH-unknown-linux-gnu -p factory-verify --bin bruk-verify --message-format=json-render-diagnostics
nextest run --profile ci --locked --offline -p factory-verify --test command --test-threads 1 $name
EOF
  diff -u expected calls
  [[ "$(ls -A "$VERIFIER_DIST")" == "$name"$'\n'"$name.sha256" ]]
  mkdir download
  cp "$VERIFIER_DIST/$name" "$VERIFIER_DIST/$name.sha256" download/
  cd download
  [[ -x "$name" ]]
  local digest
  digest="$(printf 'raw-%s-stripped' "$HOST_ARCH" | sha256sum | cut -d' ' -f1)"
  printf '%s  %s\n' "$digest" "$name" | cmp - "$name.sha256"
  [[ "$output" == *"$digest  $name"* ]]
  sha256sum -c "$name.sha256"
  echo changed >> "$name"
  run sha256sum -c "$name.sha256"
  [[ $status -ne 0 ]]
}

@test "stage and independently check a copied Linux x86-64 verifier" {
  download x86_64
}

@test "stage and independently check a copied Linux ARM64 verifier" {
  HOST_ARCH=aarch64 ELF_MACHINE=AArch64 download arm64
}

refused() {
  run bash scripts/stage-verifier.sh
  echo "$output"
  [[ $status -ne 0 ]]
  if [[ -d "$VERIFIER_DIST" ]]; then [[ -z "$(ls -A "$VERIFIER_DIST")" ]]; fi
}

@test "reject unsupported Linux hosts, wrong ELF architecture and desktop dependencies" {
  HOST_ARCH=ppc64le refused
  [[ ! -e calls ]]
  ELF_CLASS=ELF32 refused
  ELF_MACHINE=AArch64 refused
  HOST_ARCH=aarch64 refused
  INTERPRETER=/work/toolchain/ld-linux-x86-64.so.2 refused
  INTERPRETER="" refused
  HOST_ARCH=aarch64 ELF_MACHINE=AArch64 INTERPRETER=/lib64/ld-linux-x86-64.so.2 refused
  SHARED_LIBRARY=libgtk-3.so.0 refused
  ADD_RUNPATH=1 refused
  run grep '^nextest run ' calls
  [[ $status == 1 ]]
}

@test "Linux staging refuses test failures and changes to the checked binary" {
  FAIL=tests refused
  FAIL=changed refused
  [[ "$(grep -c '^nextest run ' calls)" == 2 ]]
}
