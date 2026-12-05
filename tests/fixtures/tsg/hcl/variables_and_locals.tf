variable "region" {
  type    = string
  default = "eu-west-1"
}

variable image_id {
  type = string
}

variable "zones" {
  type = list(string)
}

locals {
  prefix = "app-${var.region}"
#                     ^ defined: 1
  upper  = upper(var.region)
#                    ^ defined: 1
  tagged = "${local.prefix}-${var.image_id}"
#                   ^ defined: 15
#                                 ^ defined: 6
  first  = element(var.zones, 0)
#                      ^ defined: 10
  second = var.zones[1]
#              ^ defined: 10
  every  = var.zones[*]
#              ^ defined: 10
  broken = var.missing + local.nope
#              ^ defined:
#                              ^ defined:
}

locals {
  picked = var.region == "x" ? local.first : local.second
#              ^ defined: 1
#                                    ^ defined: 22
#                                                  ^ defined: 24
  negated = !(local.every == null)
#                   ^ defined: 26
  nested  = { name = local.tagged, zones = [var.zones, local.upper] }
#                          ^ defined: 19
#                                               ^ defined: 10
#                                                            ^ defined: 17
  lookup  = local.picked[var.region]
#                 ^ defined: 34
#                            ^ defined: 1
}
