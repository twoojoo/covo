# Read by zsh as if it were ~/.zshenv, because covo points ZDOTDIR here. Gives zsh back
# the user's own folder, where it finds the rest, and reports to covo when a command
# starts and how it ends.
if [[ -n ${COVO_ZDOTDIR+set} ]]; then
    export ZDOTDIR=$COVO_ZDOTDIR
else
    unset ZDOTDIR
fi

# The token stops text printed by a program from posing as one of our reports.
# It is not exported, so child processes never see it.
typeset -g __covo_token=$COVO_TOKEN
unset COVO_TOKEN COVO_ZDOTDIR

if [[ -o interactive ]]; then
    __covo_start() {
        # As it was typed: covo ignores the text of those hidden with a leading space.
        builtin printf '\e]2;covo;%s;start;%s\a' "$__covo_token" \
            "$(builtin printf %s "$1" | command base64 -w0)"
    }
    __covo_end() {
        builtin printf '\e]2;covo;%s;end;%s\a' "$__covo_token" "$?"
    }
    typeset -ga preexec_functions precmd_functions
    preexec_functions=(__covo_start $preexec_functions)
    precmd_functions=(__covo_end $precmd_functions)
fi

# It may choose yet another folder for the files that follow.
if [[ -r ${ZDOTDIR:-$HOME}/.zshenv ]]; then
    source "${ZDOTDIR:-$HOME}/.zshenv"
fi
