# Completion of covo for bash.
_covo() {
    local cur prev words cword split
    _init_completion -s 2> /dev/null || return
    local IFS=$'\n'
    case $prev in
        --project)
            COMPREPLY=($(compgen -W "$(covo --complete project 2> /dev/null)" -- "$cur"))
            return
            ;;
        --folder)
            _filedir -d
            return
            ;;
        --id | --project-id | --limit | -n | --show) return ;;
    esac
    $split && return
    local list=
    case ${words[1]} in
        "$cur")
            if ((cword == 1)); then
                list=$'cmd\nproject\nrun\nports\nhistory\nquit\n--help\n--new-tab\n--version'
                _filedir -d
            fi
            ;;
        cmd | command | commands)
            local action= i skip=
            for ((i = 2; i < cword; i++)); do
                case ${words[i]} in
                    --project | --id | --project-id) ((i++)) ;;
                    -*) ;;
                    *) [ -n "$action" ] && skip=1 || action=${words[i]} ;;
                esac
            done
            if [[ $cur == -* ]]; then
                list=$'--id\n--project\n--project-id\n--json\n--help'
            elif [ -z "$action" ]; then
                list=$'list\nstart\nstop\nrestart\nlogs'
            elif [ -z "$skip" ] && [[ $action == @(start|stop|restart|logs) ]]; then
                list=$(covo --complete cmd 2> /dev/null)
            fi
            ;;
        quit) list=$'--yes\n--help' ;;
        port | ports) list=$'--all\n--json\n--help' ;;
        history) list=$'--project\n--project-id\n--failed\n--limit\n--show\n--json\n--help' ;;
        project | projects | proj)
            if [[ $cur == -* ]]; then
                list=$'--id\n--json\n--help'
            elif ((cword == 2)); then
                list=$'list\nstart\nstop'
            elif ((cword == 3)) && [[ ${words[2]} == @(start|stop) ]]; then
                list=$(covo --complete project 2> /dev/null)
            fi
            ;;
        run)
            local i
            for ((i = 2; i < cword; i++)); do
                case ${words[i]} in
                    --project | --project-id | --folder) ((i++)) ;;
                    --) ((i++)); break ;;
                    -*) ;;
                    *) break ;;
                esac
            done
            if ((i < cword)) || [[ $cur != -* ]]; then
                unset IFS
                _command_offset "$i"
                return
            fi
            list=$'--project\n--project-id\n--folder\n--help\n--'
            ;;
    esac
    COMPREPLY+=($(compgen -W "$list" -- "$cur"))
}
complete -F _covo covo
