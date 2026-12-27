#!/bin/sh
# One-shot link diagnosis. Run on the appliance; reads out everything needed to
# decide whether the outbound loss is the wire, the driver, or the queue.
#
# Why a script rather than ad-hoc commands: the interesting numbers are
# *deltas*. Error counters and netstat -s only mean something before and after a
# transfer, and a run that forgets to sample one of them has to be repeated
# from scratch - which, with the appliance dropping off the network whenever it
# is poked, is not free.
#
# Deliberately read-only. It changes nothing and restarts nothing.
#
#   sh /tmp/linkdiag.sh            full run, needs the Mac listening
#   sh /tmp/linkdiag.sh quick      static facts only, no transfer

MAC=${MAC:-192.168.1.20}
IF=${IF:-bwn_pci0}
QUICK=${1:-full}

hr() { echo "------------------------------------------------------------"; }
sec() { echo; echo "== $1"; }

sec "identity"
echo "date: $(date)"
uname -a
# A virtualised guest is the single most useful fact here: both a USB NIC and a
# WiFi NIC losing large egress frames the same way is much easier to explain
# with a shared host-side path than with two independent drivers.
if [ -r /proc/cpuinfo ]; then
    echo "cpu: $(grep -m1 'model name' /proc/cpuinfo 2>/dev/null | cut -d: -f2-)"
fi
echo "dmi: $(dmideout 2>/dev/null | head -1 || echo '(no dmideout)')"
echo "kern.hostname: $(hostname)"

sec "interfaces"
ifconfig -l 2>/dev/null
for i in $IF axen0; do
    ifconfig "$i" >/dev/null 2>&1 || continue
    echo "--- $i"
    ifconfig "$i" | sed -n '1,12p'
done

sec "interface counters (before)"
for i in $IF axen0; do
    ifconfig "$i" >/dev/null 2>&1 || continue
    netstat -I "$i" -b -d 2>/dev/null | sed -n '1,12p'
done
echo "--- ip errors (before)"
netstat -s -p ip 2>/dev/null | grep -iE 'error|drop|overflow|retrans' | head -10

sec "offload / mtu (before)"
for i in $IF axen0; do
    ifconfig "$i" >/dev/null 2>&1 || continue
    echo "--- $i"
    ifconfig "$i" | tr ' ' '\n' | grep -iE '^(mtu|capabilities|media|status)' | sort -u
    ifconfig "$i" | grep -oE '<[^>]*>' | tr ',' '\n' | grep -iE 'TSO|CSUM|LRO|VLAN' | head -8
done

if [ "$QUICK" = "quick" ]; then
    echo; echo "quick mode: stopping before the transfer"
    exit 0
fi

sec "icmp size sweep (appliance -> Mac)"
# Loss by packet size, and by rate. The size gradient is the finding; the rate
# behaviour says whether it is a queue that cannot drain or a path that refuses
# the frame.
for sz in 100 500 800 1000 1200 1400; do
    printf "  %5d bytes: " "$sz"
    ping -c 10 -i 0.3 -l "$sz" "$MAC" 2>/dev/null | grep -oE '[0-9.]+% packet loss' || echo "no reply"
done
echo "  control, Mac -> appliance:"
for sz in 100 1400; do
    printf "  %5d bytes: " "$sz"
    ping -c 10 -i 0.3 -s "$sz" "$MAC" 2>/dev/null | grep -oE '[0-9.]+% packet loss' || echo "no reply"
done

sec "tcp transfer (appliance -> Mac)"
# Needs mrsperf running on the Mac:  mrsperf -l 5201 30
if [ -x /usr/local/bin/mrsperf ]; then
    /usr/local/bin/mrsperf -c "$MAC" 5201 15
else
    echo "mrsperf not installed; skipping"
fi

sec "interface counters (after)"
for i in $IF axen0; do
    ifconfig "$i" >/dev/null 2>&1 || continue
    netstat -I "$i" -b -d 2>/dev/null | sed -n '1,12p'
done
echo "--- ip errors (after)"
netstat -s -p ip 2>/dev/null | grep -iE 'error|drop|overflow|retrans' | head -10

sec "tcp stats"
netstat -s -p tcp 2>/dev/null | grep -iE 'error|retrans|timeout|duplicate|rtt' | head -12

sec "verdict inputs"
echo "Compare the ip error counters before and after:"
echo "  - Output errors rising  => the driver/queue dropped them. Nothing is"
echo "    wrong with the wire; the send path is discarding before transmission."
echo "  - Output errors flat while arrivals are short => genuine loss between"
echo "    the two hosts, and the interface is not the place it happens."
echo "  - TSO4/CHECKSUM in capabilities => try disabling them and re-run; a"
echo "    segmented-offload bug looks exactly like size-dependent egress loss."
