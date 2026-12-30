# Loaded by covo instead of ~/.bashrc: runs the user's own config first, then
# reports to covo when a command starts and how it ends.
[ -f ~/.bashrc ] && . ~/.bashrc

# The token stops text printed by a program from posing as one of our reports.
# It is not exported, so child processes never see it.
__covo_token=$COVO_TOKEN
unset COVO_TOKEN

# Repeated commands must get a new history number, otherwise they look the same
# as commands hidden with a leading space. Those stay out of the history, and
# covo does not learn their text either.
case ":$HISTCONTROL:" in
    *:ignoreboth:* | *:ignorespace:*) HISTCONTROL=ignorespace ;;
    *) HISTCONTROL= ;;
esac

__covo_last=
__covo_read() {
    local h
    h=$(HISTTIMEFORMAT= builtin history 1)
    if [[ $h =~ ^\ *([0-9]+)[*\ ]\ (.*)$ ]]; then
        __covo_num=${BASH_REMATCH[1]} __covo_cmd=${BASH_REMATCH[2]}
    else
        __covo_num= __covo_cmd=
    fi
}
__covo_start() {
    __covo_read
    [ "$__covo_num" = "$__covo_last" ] && __covo_cmd=
    printf '\e]2;covo;%s;start;%s\a' "$__covo_token" "$(printf %s "$__covo_cmd" | base64 -w0)"
}
__covo_end() {
    local s=$?
    __covo_read
    __covo_last=$__covo_num
    printf '\e]2;covo;%s;end;%s\a' "$__covo_token" "$s"
    return $s
}
PS0='$(__covo_start)'$PS0
PROMPT_COMMAND=(__covo_end "${PROMPT_COMMAND[@]}")
