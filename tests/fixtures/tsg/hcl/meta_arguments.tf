variable "names" {
  type = set(string)
}

variable "instance_count" {
  type = number
}

resource "aws_iam_user" "user" {
  for_each = var.names
#                ^ defined: 1
  name     = each.key
#                 ^ defined: 10
  path     = "/${each.value}/"
#                     ^ defined: 10
  tags = {
    owner = self.name
#                ^ defined: 12
    other = each.other
#                ^ defined:
  }
}

resource "aws_instance" "web" {
  count = var.instance_count
#             ^ defined: 5
  tag   = "web-${count.index}"
#                      ^ defined: 25
  both  = "${count.index}${self.tag}"
#                  ^ defined: 25
#                               ^ defined: 27
  extra = count.other
#               ^ defined:
  provisioner "local-exec" {
    command    = "echo ${self.tag}"
#                             ^ defined: 27
    inner_only = 1
    other      = self.inner_only
#                     ^ defined:
  }
}

data "aws_ami" "base" {
  filter_name = "base"
  lookup      = self.filter_name
#                    ^ defined: 44
}

module "svc" {
  source   = "./svc"
  for_each = var.names
  label    = each.key
#                 ^ defined: 51
}

locals {
  loose   = each.value
#                ^ defined:
  idx     = count.index
#                 ^ defined:
  oneself = self.name
#                ^ defined:
  here    = path.module
#                ^ defined:
  ws      = terraform.workspace
#                     ^ defined:
}

provider "aws" {
  alias  = "west"
  region = var.names
#              ^ defined: 1
}

resource "aws_instance" "west" {
  provider = aws.west
#                ^ defined:
}
