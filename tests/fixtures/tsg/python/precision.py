import os as operating
from collections import OrderedDict as OD

counter = 0

def local_shadows(counter):
    counter = counter + 1
#             ^ defined: 6
    return counter
#          ^ defined: 7

def uses_global():
    return counter
#          ^ defined: 4

def inner_scope():
    value = 1
    def inner():
        value = 2
        return value
#              ^ defined: 19
    return value
#          ^ defined: 17

def closure():
    captured = 1
    def reader():
        return captured
#              ^ defined: 26
    return reader

class Box:
    size = 1

    def method(self, other):
        return size
#              ^ defined:
        return self.size
#                   ^ defined: 33
        return other
#              ^ defined: 35

    def second(self):
        return method
#              ^ defined:

def comprehension(items):
    squares = [i * i for i in items]
#              ^ defined: 48
    return i
#          ^ defined:

def lambdas():
    f = lambda counter: counter + 1
#                       ^ defined: 54
    return counter
#          ^ defined: 4

def imports():
    operating.path
#   ^ defined: 1
    OD()
#   ^ defined: 2
    os
#   ^ defined:

def same_name_other_function(counter):
    return counter
#          ^ defined: 67

for loop in range(3):
    print(loop)
#         ^ defined: 71

try:
    pass
except ValueError as err:
    print(err)
#         ^ defined: 77
print(err)
