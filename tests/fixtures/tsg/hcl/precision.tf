variable "name" {}
output "name" {
  value = local.name
#               ^ defined: 47
}
module "name" {
  source = "./m"
  for_each = var.name
#                ^ defined: 1
  providers = { aws = aws.west }
}
data "aws_ami" "name" {
  count = 2
  filter = data.aws_ami.name.id
#                       ^ defined: 12
}
resource "aws_instance" "name" {
  for_each = toset(var.name)
#                      ^ defined: 1
  ami = each.value
#            ^ defined: 18
  tag = count.index
#             ^ defined:
  nested {
    key = each.key
#              ^ defined: 18
  }
  dynamic "ebs" {
    for_each = var.name
    content {
      size = ebs.value
#            ^ defined: 28
      other = self.ami
#                  ^ defined: 20
    }
  }
}
resource "aws_eip" "plain" {
  a = each.value
#          ^ defined:
  b = count.index
#           ^ defined:
  c = self.ami
#          ^ defined:
}
locals {
  name = "x"
  all = [for name in var.name : name]
#                        ^ defined: 1
#                               ^ defined: 48
  deep = [
    for s in [1] : [
      for s in s : s
#              ^ defined: 52
#                  ^ defined: 53
    ]
  ]
  ref = local.name
#             ^ defined: 47
  inst = aws_instance.name.id
#                     ^ defined: 17
  mod = module.name.out
#              ^ defined: 6
  none = module.missing
#               ^ defined:
  tpl = "${var.name}-${local.name}"
#              ^ defined: 1
#                            ^ defined: 47
}
