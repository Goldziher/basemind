SOURCES = ["a", "b"]

UPPER = [s.upper() for s in SOURCES if s]
#        ^ defined: 3
#                           ^ defined: 1
#                                      ^ defined: 3

PAIRS = {"a": 1}
BY_NAME = {k: v for k, v in PAIRS}
#          ^ defined: 9
#             ^ defined: 9
#                           ^ defined: 8

leak = s
#      ^ defined:

def names(items):
    return [item.name for item in items]
    #       ^ defined: 18
    #                             ^ defined: 17
