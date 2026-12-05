ITEMS = ["a", "b"]

def collect(flag):
    result = []
    for item in ITEMS:
    #           ^ defined: 1
        if flag:
        #  ^ defined: 3
            result.append(item)
            #^ defined: 4, 14, 18
            #             ^ defined: 5
        elif item:
        #    ^ defined: 5
            result += [item]
            #^ defined: 4, 14, 18
            #          ^ defined: 5
        else:
            result = result + [item]
            #        ^ defined: 4, 14, 18
            #                  ^ defined: 5
    return result
    #      ^ defined: 4, 14, 18

for name in ITEMS:
#           ^ defined: 1
    last = name
    #      ^ defined: 24

if ITEMS:
#  ^ defined: 1
    picked = ITEMS[0]
    #        ^ defined: 1
else:
    picked = None

chosen = picked if ITEMS else None
#        ^ defined: 31, 34
#                  ^ defined: 1
flagged = not picked
#             ^ defined: 31, 34
both = picked and last
#      ^ defined: 31, 34
#                 ^ defined: 26
smaller = picked < last
#         ^ defined: 31, 34
#                  ^ defined: 26
neg = -len(ITEMS)
#          ^ defined: 1
first = ITEMS[0:2]
#       ^ defined: 1
pair = {picked: last}
#       ^ defined: 31, 34
#               ^ defined: 26
