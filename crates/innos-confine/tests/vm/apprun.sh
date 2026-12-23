#!/bin/sh
echo "from=AppImage $1"
echo "label=$(cat /proc/self/attr/apparmor/current)"
echo "doc=$(cat "$HOME/Documents/taxes.txt")"
