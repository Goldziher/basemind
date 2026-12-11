level=info
caller() {
  local private=1
  reader
}
reader() {
  echo "$level"
#        ^ defined: 1
  echo "$private"
#        ^ defined: 3
}
lonely() {
  echo "$private"
#        ^ defined:
}
