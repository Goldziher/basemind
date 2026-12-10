counter = 0

def bump():
    global counter
    counter = counter + 1
#             ^ defined: 1
    return counter
#          ^ defined: 1

def outer():
    n = 0
    def inner():
        nonlocal n
        n = n + 1
#           ^ defined: 11
        return n
#              ^ defined: 11
    return inner
