export LC_ALL=C
fast() {
    awk '
    FILENAME == "/proc/stat" { if ($1 == "cpu") { $1 = ""; print "STAT=" $0 } else if ($1 ~ /^cpu[0-9]/) cores++; next }
    FILENAME == "/proc/meminfo" { if ($1 == "MemTotal:") total = $2; else if ($1 == "MemAvailable:") { free = $2; nextfile } next }
    { uptime = $1 }
    END { print "CORES=" cores; printf "MEM=%.0f %.0f\n", total, free; print "UPTIME=" uptime }
    ' /proc/stat /proc/meminfo /proc/uptime
}
t=""; command -v timeout >/dev/null 2>&1 && t="timeout 5"
full() {
    echo "FULL=1"
    $t df -kP 2>/dev/null | awk 'NR > 1 && $1 ~ /^\// && $1 !~ /^\/dev\/loop/ { m = $6; for (i = 7; i <= NF; i++) m = m " " $i; printf "DISK=%s|%.0f|%.0f|%s\n", $1, $3 * 1024, $4 * 1024, m }'
    if command -v systemctl >/dev/null 2>&1; then
        $t systemctl list-units --state=failed --no-legend --plain 2>/dev/null | awk 'NF { print "FAILED=" $1 }'
    fi
    if command -v docker >/dev/null 2>&1; then
        $t docker ps -a --format 'CTR={{.Names}}|{{.State}}|{{.Status}}' 2>/dev/null
    fi
}
# Nothing may follow the loop: shells that do not read ahead would take it as a request.
echo READY
while read -r mode; do
    fast </dev/null
    [ "$mode" = full ] && full </dev/null
    echo END
done
