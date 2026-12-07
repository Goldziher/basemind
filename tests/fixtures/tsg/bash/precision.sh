#!/usr/bin/env bash
name="global"
count=0

show() {
  local name="local"
  echo "$name"
#        ^ defined: 6
  echo "$count"
#        ^ defined: 3, 14
}

bump() {
  count=1
  echo "$count"
#        ^ defined: 3, 14
  echo "$name"
#        ^ defined: 2
}

multi() {
  local a b=2
  echo "$a $b"
#        ^ defined: 22
#           ^ defined: 22
}

echo "$name"
#      ^ defined: 2
echo "$a"
#      ^ defined:

name() { echo hi; }
name
#^ defined: 33
show
#^ defined: 5

for item in 1 2; do
  echo "$item"
#        ^ defined: 39
done
echo "$1 $UNSET ${missing:-x}"
#      ^ defined:
#         ^ defined:
#                 ^ defined:
