# --- path: app/main.tf ---
module "net" {
  source = "./net"
}

resource "aws_vpc" "main" {
  cidr_block = var.cidr
#                  ^ defined: 21
  tags       = local.tags
#                    ^ defined: 34
  zone       = var.zone
#                  ^ defined: 25, 29
  region     = var.region
#                  ^ defined:
  image      = data.aws_ami.base.id
#                           ^ defined: 37
  own        = aws_vpc.main.id
#                      ^ defined: 6
}
# --- path: app/variables.tf ---
variable "cidr" {
  type = string
}

variable "zone" {
  type = string
}
# --- path: app/more.tf ---
variable "zone" {
  type = string
}
# --- path: app/locals.tf ---
locals {
  tags = {}
}
# --- path: app/data.tf ---
data "aws_ami" "base" {
  most_recent = true
}
# --- path: app/outputs.tf ---
output "vpc" {
  value = aws_vpc.main.id
#                 ^ defined: 6
}

output "net" {
  value = module.net.vpc_id
#                    ^ defined: 61
}

output "net_name" {
  value = module.net
#                ^ defined: 2
}

output "gone" {
  value = module.net.missing
#                    ^ defined:
}
# --- path: app/net/outputs.tf ---
output "vpc_id" {
  value = "x"
}
# --- path: other/region.tf ---
variable "region" {
  type = string
}
