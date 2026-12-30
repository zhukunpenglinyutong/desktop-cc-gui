#!/bin/sh
printf '%s\n' "$$" >> launches
echo '{"type":"system","subtype":"init","session_id":"buddy-session"}'
while IFS= read -r line; do
    case "$line" in
        *'"type":"user"'*)
            case "$line" in
                *buddy-diagnostics*) echo old-stdout; echo old-stderr >&2 ;;
                *buddy-error*) echo current-stdout; exit 3 ;;
            esac
            printf '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"%s"}}}\n' "$$"
            case "$line" in *buddy-broken*) exec 0<&- ;; esac
            echo '{"type":"result","subtype":"success","session_id":"buddy-session"}'
            case "$line" in *buddy-partial*) printf '{"late":' ;; esac
            case "$line" in *buddy-broken*) sleep 60 ;; esac
            ;;
    esac
done
