square = lambda x: x * x
#                  ^ defined: 1
#                      ^ defined: 1

offset = 1
shift = lambda v: v + offset
#                 ^ defined: 6
#                     ^ defined: 5

ordered = sorted(["b"], key = lambda i: i.lower())
#                                       ^ defined: 10

def apply(f, v):
    return f(v)
    #      ^ defined: 13
    #        ^ defined: 13

result = apply(square, 2)
#        ^ defined: 13
#              ^ defined: 1

leaked = v
#        ^ defined:
