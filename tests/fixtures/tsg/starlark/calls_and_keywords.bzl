DEPS = ["//a"]

def my_macro(name, deps = [], visibility = None, **kwargs):
    native.cc_library(
    #^ defined:
        name = name,
        #      ^ defined: 3
        deps = deps + DEPS,
        #      ^ defined: 3
        #             ^ defined: 1
        visibility = visibility,
        #            ^ defined: 3
        **kwargs
        # ^ defined: 3
    )

my_macro(
    name = "m",
    deps = DEPS,
    #      ^ defined: 1
)

def attrs(ctx):
    files = ctx.attr.srcs
    #       ^ defined: 23
    first = ctx.files[0]
    #       ^ defined: 23
    mapping = {ctx.label: files}
    #          ^ defined: 23
    #                     ^ defined: 24
    return struct(a = first, b = mapping, c = ctx.actions.run(inputs = files))
    #                 ^ defined: 26
    #                            ^ defined: 28
    #                                         ^ defined: 23
    #                                                                  ^ defined: 24
