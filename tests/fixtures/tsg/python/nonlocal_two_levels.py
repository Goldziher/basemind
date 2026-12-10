def outer():
    count = 0
    def middle():
        def inner():
            nonlocal count
            count = count + 1
#                   ^ defined: 2
            return count
#                  ^ defined: 2
        return inner
    return middle
