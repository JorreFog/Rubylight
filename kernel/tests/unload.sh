#!/bin/bash
# Loads and unloads the module at bad moments: with displays in their grace
# period, right as it ends, under open descriptors, and many times over.
#
#   unload.sh MODULE.ko RVD_TEST [rounds]
module=$1 test=$2 rounds=${3:-30}
failed=0
check() {
	if [ $1 = 0 ]; then echo "ok $2"; else echo "not ok $2"; failed=1; fi
}
loaded() { grep -q '^rubylight_vdisplay ' /proc/modules; }

loaded && rmmod rubylight_vdisplay
insmod "$module" || exit 1

"$test" leave-grace > /dev/null && rmmod rubylight_vdisplay && ! loaded
check $? "unload with displays in grace"
sleep 3

bad=0
for ((i = 0; i < rounds; i++)); do
	insmod "$module" || bad=1
	# From just before the end of the grace period to just after it
	RVD_GRACE_MS=60 "$test" leave-grace > /dev/null || bad=1
	sleep 0.0$((i % 70 / 10))$((i % 10))
	rmmod rubylight_vdisplay || bad=1
done
check $bad "unload as grace ends, $rounds times"

insmod "$module"
exec 9<> /dev/rubylight-vdisplay
rmmod rubylight_vdisplay 2> /dev/null
[ $? != 0 ] && loaded
check $? "no unload under an open descriptor"
exec 9>&-
rmmod rubylight_vdisplay
check $? "unload after it is closed"

bad=0
for ((i = 0; i < rounds; i++)); do insmod "$module" && rmmod rubylight_vdisplay || bad=1; done
check $bad "load and unload $rounds times"
insmod "$module"
"$test" frame > /dev/null
check $? "works after all that"
rmmod rubylight_vdisplay
exit $failed
