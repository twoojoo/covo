# Loaded by covo after the user's own config: reports to covo when a command starts and
# how it ends.

# The token stops text printed by a program from posing as one of our reports.
# It is not exported, so child processes never see it.
set -g __covo_token $COVO_TOKEN
set -e COVO_TOKEN
set -g __covo_status 0

function __covo_start --on-event fish_preexec
    # As it was typed: covo ignores the text of those hidden with a leading space.
    set -l text
    if test -z "$fish_private_mode"
        set text (printf %s "$argv[1]" | command base64 -w0)
    end
    printf '\e]2;covo;%s;start;%s\a' $__covo_token "$text"
end

function __covo_done --on-event fish_postexec
    set -g __covo_status $status
end

# After an empty line too, and for the first prompt.
function __covo_end --on-event fish_prompt
    printf '\e]2;covo;%s;end;%s\a' $__covo_token $__covo_status
end
