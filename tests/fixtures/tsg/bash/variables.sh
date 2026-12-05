name="world"
count=0
echo "hello $name"
#             ^ defined: 1
count=1
echo "${count}"
#        ^ defined: 2, 5
echo "$unset_var"
#       ^ defined:
export EXPORTED=/tmp
echo $EXPORTED
#      ^ defined: 10
declare -a items
echo "${items[0]}"
#        ^ defined: 13
for entry in a b c; do
  echo "$entry"
#         ^ defined: 16
done
name() { echo "a function named like the variable"; }
name
# ^ defined: 20
echo "$name"
#       ^ defined: 1
