set -eu
: > ran
while IFS= read -r line; do
    case "$line" in
        gate) touch gated; for i in $(seq 1 500); do [ ! -e release-stdin ] || break; sleep .02; done; [ -e release-stdin ] || exit 88 ;;
        pad:*) printf 'padded:%s\n' "${#line}" ;;
        linger) touch lingering; sleep .3 ;;
        quit) exit 23 ;;
        burst) awk 'BEGIN {for(i=0;i<4096;i++) printf "%06d:%0250d\n",i,0}'; touch burst-done ;;
        long) awk 'BEGIN {for(i=0;i<1100000;i++) printf "x"; print ""}' ;;
        trap-term) trap '' TERM; touch ignoring ;;
        ignore) trap '' TERM; touch ignoring; sleep 20 ;;
        residual) sh -c 'trap "" TERM; echo $$ > residual; exec sleep 12' & ;;
        detached) setsid sh -c 'echo ready > detached; read token < release-worker; echo $token > survived' </dev/null >/dev/null 2>&1 & ;;
        sleep) sleep 0.1 ;;
        *) printf 'ack:%s\n' "$line"; printf 'err:%s\n' "$line" >&2 ;;
    esac
done
touch saw-eof
