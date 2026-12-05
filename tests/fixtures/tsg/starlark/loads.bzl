load("//tools:defs.bzl", "my_rule", helper = "helper_fn")
load(":local.bzl", "other")
load(
    "//multi:line.bzl",
    "one",
    two = "z",
)

my_rule(name = "app")
#^ defined: 1
value = helper(other)
#       ^ defined: 1
#              ^ defined: 2

def macro():
    return one + two
    #      ^ defined: 5
    #            ^ defined: 6

unknown(value)
#^ defined:
#       ^ defined: 11
