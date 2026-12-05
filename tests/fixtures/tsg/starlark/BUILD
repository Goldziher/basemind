load("//tools:defs.bzl", "my_library")

my_library(
#^ defined: 1
    name = "lib",
    srcs = ["lib.py"],
)

my_library(
    name = "app",
    deps = [":lib", ":missing", "//other:lib"],
    #        ^ defined: 5
    #                ^ defined:
    #                                   ^ defined:
)

filegroup(name = "all", srcs = [":app"] + [":lib"], data = ":app")
#                                ^ defined: 10
#                                           ^ defined: 5
#                                                           ^ defined: 10

viaassign = my_library(name = "assigned", deps = [":app"])
#           ^ defined: 1
#                                                  ^ defined: 10

lib = "variable"
emit(lib)
#    ^ defined: 26
