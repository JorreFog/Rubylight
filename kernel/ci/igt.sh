#!/bin/bash
# In the guest: run IGT's KMS tests on a virtual display that offers everything.
#
#   igt.sh TESTS_DIR VDISPLAY test[@subtest]...
#
# The display is $IGT_MODE; the default suits emulated guests, where computing a CRC
# takes longer than a frame at high rates. One line per subtest that did not pass, then totals. Full logs: $IGT_LOGS, or /tmp/igt.
dir=$1 vdisplay=$2 mode=${IGT_MODE:-1024x768@30}
shift 2
logs=${IGT_LOGS:-/tmp/igt}
mkdir -p "$logs"
"$vdisplay" "$mode" --all --quiet --seconds 100000 > "$logs/vdisplay.log" 2>&1 &
holder=$!
sleep 1
for spec in "$@"; do
	test=${spec%@*}
	# QEMU's 9p does not survive a suspend, which would lose the results.
	args=(--run-subtest '*,!*suspend*')
	[ "$test" = "$spec" ] || args=(--run-subtest "${spec#*@}")
	"$dir/$test" --list-subtests > /dev/null 2>&1 || args=()
	log=$logs/$(echo "$spec" | tr -c "a-zA-Z0-9_\n" _).log
	timeout ${IGT_TIMEOUT:-120} "$dir/$test" "${args[@]}" > "$log" 2>&1
	status=$?
	pass=$(grep -cE '^(Subtest|Dynamic subtest) .*: SUCCESS' "$log")
	fails=$(grep -E '^(Subtest|Dynamic subtest) .*: (FAIL|CRASH|TIMEOUT)' "$log")
	skip=$(grep -cE '^Subtest .*: SKIP' "$log")
	echo "$spec: exit $status, $pass passed, $(echo -n "$fails" | grep -c .) failed, $skip skipped"
	[ -z "$fails" ] || echo "$fails" | sed 's/^/    /'
done
kill $holder
dmesg | grep -E 'WARNING|BUG|Oops' | sed 's/^/dmesg: /'
