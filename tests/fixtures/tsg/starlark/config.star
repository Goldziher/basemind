NAMESPACE = "prod"

def build(env):
    return NAMESPACE + env
    #      ^ defined: 1
    #                  ^ defined: 3

def main(ctx):
    return build(ctx)
    #      ^ defined: 3
    #            ^ defined: 8
