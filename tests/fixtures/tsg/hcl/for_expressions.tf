variable "subnets" {
  type = list(object({ id = string }))
}

variable "tags" {
  type = map(string)
}

locals {
  ids = [
    for s in var.subnets : s.id
#                ^ defined: 1
#                          ^ defined: 11
  ]
  filtered = [
    for s in var.subnets : s.id if s.id != ""
#                          ^ defined: 16
#                                  ^ defined: 16
  ]
  by_key = {
    for k, v in var.tags : k => upper(v)
#                   ^ defined: 5
#                          ^ defined: 21
#                                     ^ defined: 21
  }
  nested = [
    for outer in var.subnets : [
      for inner in outer.tags : "${outer.id}-${inner}"
#                  ^ defined: 27
#                                  ^ defined: 27
#                                              ^ defined: 28
    ]
  ]
  leak = s
#        ^ defined:
  after = k
#         ^ defined:
}
