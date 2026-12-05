#!/usr/bin/env bash
source ./lib.sh
# ^ defined:
. ./other.sh
#    ^ defined:
main() {
  helper_from_lib
#   ^ defined:
}
main
# ^ defined: 6
