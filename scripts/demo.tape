# Records the demo with VHS (https://github.com/charmbracelet/vhs), version 2 or later.
#
# Hold the last frame for 5 seconds before the GIF repeats.
# ffmpeg -y -i target/demo.gif -c copy -loop 0 -final_delay 500 target/demo-loop.gif

Output target/demo.gif
Output target/demo.mp4

Set Theme OneDark
Set FontSize 18
Set Width 1100
Set Height 700
Set Padding 20
Set TypingSpeed 50ms

# The tap interface only reaches the host, and the demo needs the internet.
Env OCTOPOS_NET "user"

Hide
Type@1ms "cargo build --release && rm -f target/demo.img && scripts/mkfs.sh target/demo.img && clear && echo ready"
Enter
Wait+Screen@300s /(?m)^ready/
Type@1ms "clear; scripts/qemu.sh target/demo.img target/riscv64gc-unknown-none-elf/release/octopos"
Show
Enter

# Boot. Each later command waits for the octopos prompt, which is a `$` alone on the last line.
Wait+Screen /exec init/
Wait /^\$ *$/
Sleep 2s

# Pipes and redirection
Type "ls | grep dhcpc"
Enter
Wait /^\$ *$/
Sleep 1s

Type "echo hello from octopos > hello; cat hello"
Enter
Wait /^\$ *$/
Sleep 1s

# DHCP: init started dhcpc at boot, so the lease is already there.
Type "cat /log/dhcpc.if2"
Enter
Wait /^\$ *$/
Sleep 2s

Type "ip addr"
Enter
Wait /^\$ *$/
Sleep 2s

# DNS, ICMP and Ctrl-C
Type "ping example.com 20"
Enter
Wait+Screen /seq=2/
Sleep 500ms
Ctrl+C
Wait /^\$ *$/
Sleep 1s

# NTP: ntpd retries until DHCP has set a DNS server, and is done by this point. Only the last line
# is shown, to leave out the failed first attempt.
Type "tail -n 1 /log/ntpd"
Enter
Wait /^\$ *$/
Sleep 2s

Type "date"
Enter
Wait /^\$ *$/
Sleep 1s

# UDP between two processes. The listener prints while sh prints its prompt, so `sleep` holds the
# prompt back to keep the two from mixing.
Type "udp listen 9000 &"
Enter
Wait /^\$ *$/
Sleep 500ms

Type "echo hello | udp send 127.0.0.1 9000; sleep 1"
Enter
Wait+Screen /\]: hello/
Wait /^\$ *$/
Sleep 1s

Type "ps"
Enter
Wait /^\$ *$/
Sleep 3s

Type "poweroff"
Enter
Wait+Screen /powering off/
Sleep 1s
