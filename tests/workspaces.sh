#!/usr/bin/env bash
# Run from the source root with the compiled RAMshift binary as argument.
set -euo pipefail
arena=$(realpath -- "${1:?expected path to ramshift}")
work=$(mktemp -d "${RAMSHIFT_TEST_TMPDIR:-/dev/shm}/ramshift-cargo.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export XDG_CONFIG_HOME="$work/config" TMPDIR="$work"
mkdir -p "$XDG_CONFIG_HOME/ramshift" "$work/git checkout/.git"
printf 'root = "%s/slots"\n' "$work" >"$XDG_CONFIG_HOME/ramshift/config.toml"
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR CARGO_BUILD_BUILD_DIR
# Create BOTH trees before compiling. Cargo can otherwise see the newer
# timestamp and rebuild even when two same-named packages share a cache.
for package in a b; do
    mkdir -p "$work/git checkout/$package/src"
    cd "$work/git checkout/$package"
    printf '[package]\nname="same"\nversion="0.1.0"\nedition="2021"\n' >Cargo.toml
    printf 'fn main(){println!("%s");} #[test] fn identity(){assert_eq!("%s","a");}\n' \
        "$package" "$package" >src/main.rs
    cargo generate-lockfile --offline
done

for mode in target build init; do
    if [[ $mode == init ]]; then
        eval "$("$arena" init)"
        [[ $(type -t cargo) == function ]]
        invoke() { cargo "$@"; }
    else
        invoke() { "$arena" run --pool=1 --name "$mode" --cargo-mode "$mode" -- cargo "$@"; }
    fi
    for package in a b a; do
        cd "$work/git checkout/$package"
        executable=target/debug/same
        if [[ $mode == target ]]; then
            executable=$("$arena" run --pool=1 --name "$mode" -- printenv CARGO_TARGET_DIR)/debug/same
        fi
        invoke build --quiet --frozen
        [[ $("$executable") == "$package" ]]
        rc=0
        invoke test --quiet --frozen >"$work/log" 2>&1 || rc=$?
        if [[ $package == a ]]; then
            [[ $rc == 0 ]]
            grep -q '1 passed' "$work/log"
        else
            [[ $rc == 101 ]]
            grep -q '1 failed' "$work/log"
        fi
    done
    if [[ $mode == init ]]; then ramshift_off; fi
done
