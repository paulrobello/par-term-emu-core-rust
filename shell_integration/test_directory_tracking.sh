#!/bin/bash
# Test script to verify directory tracking in TUI

echo "Testing OSC 7 directory tracking..."
echo "You should see the StatusBar update with the current directory"
echo ""

# Percent-encode the path: a raw control character would end the OSC early
send_cwd() {
    local LC_ALL=C path="" char code i
    for (( i = 0; i < ${#PWD}; i++ )); do
        char="${PWD:i:1}"
        if [[ "$char" != [a-zA-Z0-9/._~-] ]]; then
            printf -v code '%d' "'$char"
            printf -v char '%%%02X' "$(( code & 255 ))"
        fi
        path+="$char"
    done
    printf "\033]7;file://%s%s\007" "$(hostname)" "$path"
}

# Send OSC 7 with current directory
send_cwd

echo "Current directory: $PWD"
sleep 1

# Change to home directory
cd ~
send_cwd
echo "Changed to: $PWD"
sleep 1

# Change to /tmp
cd /tmp
send_cwd
echo "Changed to: $PWD"
sleep 1

# Back to original directory
cd -
send_cwd
echo "Back to: $PWD"
