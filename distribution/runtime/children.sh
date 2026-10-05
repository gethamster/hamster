# Sourced by module entrypoints; each launched process is essential.
pids=''
launch() {
    "$@" &
    pids="$pids $!"
}
stop_children() {
    trap '' TERM INT
    for pid in $pids; do kill -TERM "$pid" 2>/dev/null || :; done
    for attempt in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
        alive=0
        for pid in $pids; do kill -0 "$pid" 2>/dev/null && alive=1 || :; done
        [ "$alive" -ne 0 ] || break
        sleep 0.1
    done
    for pid in $pids; do kill -KILL "$pid" 2>/dev/null || :; done
    for pid in $pids; do wait "$pid" 2>/dev/null || :; done
}
trap 'stop_children; exit 143' TERM
trap 'stop_children; exit 130' INT
monitor_children() {
    while :; do
        for pid in $pids; do
            if ! kill -0 "$pid" 2>/dev/null; then
                status=0
                wait "$pid" || status=$?
                stop_children
                # An essential daemon exiting successfully still ends the group.
                [ "$status" -ne 0 ] || status=1
                exit "$status"
            fi
        done
        sleep 1 &
        wait $! || :
    done
}
