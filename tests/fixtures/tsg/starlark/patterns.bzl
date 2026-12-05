first, second = 1, 2
head, *tail = [1, 2, 3]

for key, value in {"a": 1}.items():
    emit(key, value)
    #    ^ defined: 4
    #         ^ defined: 4

use = first + second + head + tail
#     ^ defined: 1
#             ^ defined: 1
#                      ^ defined: 2
#                             ^ defined: 2

for ix in range(3):
    last = ix
    #      ^ defined: 15

def unpack(pair):
    left, right = pair
    #             ^ defined: 19
    return left + right
    #      ^ defined: 20
    #             ^ defined: 20
