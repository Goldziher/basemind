#!/usr/bin/env bash
greet() {
  echo "hello"
}
function farewell {
  echo "bye"
}
greet
# ^ defined: 2
farewell
# ^ defined: 5
missing_command
# ^ defined:
