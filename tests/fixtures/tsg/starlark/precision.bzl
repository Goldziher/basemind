load("//pkg:defs.bzl", "helper", renamed = "orig")

name = "module"
count = 0

def uses_param(name, extra = name):
#                            ^ defined: 3
    return name
#          ^ defined: 6

def uses_local():
    count = 1
    return count
#          ^ defined: 12

def uses_module():
    return count
#          ^ defined: 4

def nested(arg):
    inner = arg
    def deeper():
        return inner + arg
#              ^ defined: 21
#                      ^ defined: 20
    return deeper
#          ^ defined: 22

def comprehension(items):
    squares = [i * i for i in items]
#              ^ defined: 30
#                             ^ defined: 29
    return i
#          ^ defined:

def keywords(value):
    return helper(value = value, name = 1)
#          ^ defined: 1
#                         ^ defined: 36

def loads():
    return renamed(orig)
#          ^ defined: 1
#                  ^ defined:

cc_library(
    name = "lib",
    deps = [":lib", ":missing"],
#            ^ defined: 47
#                    ^ defined:
)

lib = 1

x = lambda count: count + 1
#                 ^ defined: 55
y = count
#   ^ defined: 4
