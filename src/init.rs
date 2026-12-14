use crate::Result;
use std::{
    env,
    io::{self, Write},
};

// Use the executable that emitted the hook, even after changing directories.
// Bash $'...' accepts the byte escapes from escape_ascii, including \' and \xNN.
pub fn print(lite: bool) -> Result<u8> {
    let exe = env::current_exe()?;
    let path = exe.as_os_str().as_encoded_bytes().escape_ascii();
    let opts = if lite {
        "--cargo-mode=scratch"
    } else {
        "--pool=1 --cargo-mode=build"
    };
    let script = BASH
        .replace("@OPTS@", opts)
        .replace("@ARENA@", &path.to_string());
    io::stdout().lock().write_all(script.as_bytes())?;
    Ok(0)
}

const BASH: &str = r#"if [[ -z ${BASH_VERSION-} || -n ${ZSH_VERSION-} ]] ||
   (( BASH_VERSINFO[0] < 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] < 2) )); then
    printf '%s\n' 'ramshift init requires Bash 4.2 or newer' >&2
    false
elif builtin alias cargo &>/dev/null || builtin declare -F cargo &>/dev/null ||
     builtin alias ramshift_off &>/dev/null || builtin declare -F ramshift_off &>/dev/null ||
     builtin declare -p _ramshift_cargo &>/dev/null; then
    builtin printf '%s\n' 'ramshift init: cargo, ramshift_off or _ramshift_cargo already defined' >&2
    builtin false
else
    function cargo {
        local _arena_cmd="${1-}" _arena_arg
        if [[ $_arena_cmd == +?* ]]; then _arena_cmd=${2-}; fi
        for _arena_arg in "$@"; do
            case $_arena_arg in
                --) break ;;
                --target-dir|--target-dir=*|--manifest-path|--manifest-path=*|--config|--config=*|--release|--profile|--profile=*|-r*|-[!-]*r*)
                    _arena_cmd=
                    break ;;
            esac
        done
        if [[ -v CARGO_TARGET_DIR || -v CARGO_BUILD_TARGET_DIR || -v CARGO_BUILD_BUILD_DIR ]]; then
            _arena_cmd=
        fi
        # Cargo names are case-sensitive even under shopt -s nocasematch.
        if builtin test "$_arena_cmd" = build || builtin test "$_arena_cmd" = check ||
           builtin test "$_arena_cmd" = test ||
           builtin test "$_arena_cmd" = clippy; then
            command $'@ARENA@' run @OPTS@ --full-debug -- cargo "$@"
        else
            command cargo "$@"
        fi
    }
    function ramshift_off {
        if [[ -n ${_ramshift_cargo-} ]] && builtin test "$(builtin declare -f cargo)" = "$_ramshift_cargo"; then
            builtin unset -f cargo || return
        fi
        builtin unset -v _ramshift_cargo
        builtin unset -f ramshift_off
    }
    builtin export -nf cargo ramshift_off
    builtin declare -g "_ramshift_cargo=$(builtin declare -f cargo)"
    builtin export -n _ramshift_cargo
fi
"#;
