def make_adder(n):
    def add(x):
        return x + n
        #      ^ defined: 2
        #          ^ defined: 1
    return add
    #      ^ defined: 2

def local_only():
    secret = 1
    return secret
    #      ^ defined: 10

secret
#^ defined:

def call_later():
    return defined_below()
    #      ^ defined: 21

def defined_below():
    return 1

def parameter_is_local(value):
    return value
    #      ^ defined: 24

value
#^ defined:
