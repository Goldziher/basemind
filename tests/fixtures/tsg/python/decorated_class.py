def deco(cls):
    return cls


@deco
#^ defined: 1
class A:
    pass


print(A)
#     ^ defined: 7
