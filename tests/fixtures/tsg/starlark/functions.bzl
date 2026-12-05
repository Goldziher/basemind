def helper(x):
    return x
    #      ^ defined: 1

def outer(a, b = 1, *args, **kwargs):
    c = helper(a)
    #   ^ defined: 1
    #          ^ defined: 5
    return c, b, args, kwargs, a
    #      ^ defined: 6
    #         ^ defined: 5
    #            ^ defined: 5
    #                  ^ defined: 5
    #                          ^ defined: 5

def fact(n):
    return n * fact(n - 1)
    #      ^ defined: 16
    #          ^ defined: 16
    #               ^ defined: 16

DEFAULT = 4

def with_default(size = DEFAULT):
#                       ^ defined: 22
    return size
    #      ^ defined: 24

def keyword_call():
    return helper(x = DEFAULT)
    #      ^ defined: 1
    #             ^ defined:
    #                 ^ defined: 22
