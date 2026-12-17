locals {
  prefix = "app-${var.region}"
}

resource "aws_s3_bucket" "logs" {
  for_each = var.names
  bucket   = "${local.prefix}-${each.key}"
  tags = {
    Self = self.id
  }
}

resource "aws_instance" "web" {
  count         = 2
  subnet_id     = aws_s3_bucket.logs["a"].id
  user_data     = data.aws_ami.base.id
  instance_type = "t${count.index}"
}

data "aws_ami" "base" {
  most_recent = true
}

module "net" {
  source = "./modules/net"
  region = var.region
}

output "vpc" {
  value = module.net.vpc_id
}

output "bad" {
  value = var.missing
}
