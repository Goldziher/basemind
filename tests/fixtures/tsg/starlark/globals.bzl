def use():
    return LIMIT
    #      ^ defined: 5

LIMIT = 10

count = 0
count += 1
#^ defined: 7, 8

first = 1
first = 2
second = first
#        ^ defined: 11, 12

total = LIMIT + count
#       ^ defined: 5
#               ^ defined: 7, 8

builtin = len([])
#         ^ defined:

def bump():
    return count
    #      ^ defined: 7, 8
