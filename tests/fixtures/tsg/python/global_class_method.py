counter = 0

class Config:
    def reset(self):
        global counter
        if self:
            counter = 1
            print(counter)
#                 ^ defined: 1, 7
        return counter
#              ^ defined: 1, 7
