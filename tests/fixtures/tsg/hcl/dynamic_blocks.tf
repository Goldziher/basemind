variable "ports" {
  type = list(number)
}

variable "cidrs" {
  type = list(string)
}

resource "aws_security_group" "web" {
  name = "web"

  dynamic "ingress" {
    for_each = var.ports
#                  ^ defined: 1
    content {
      from_port   = ingress.value
#                   ^ defined: 12
      to_port     = ingress.key
#                   ^ defined: 12
      cidr_blocks = var.cidrs
#                       ^ defined: 5
    }
  }

  egress {
    from_port = ingress.value
#               ^ defined:
  }
}
