data "aws_ami" "ubuntu" {
  most_recent = true
}

resource "aws_ami" "ubuntu" {
  name = "copy"
}

data aws_vpc default {
  default = true
}

resource "aws_instance" "app" {
  ami    = data.aws_ami.ubuntu.id
#                       ^ defined: 1
  copy   = aws_ami.ubuntu.id
#                  ^ defined: 5
  both   = "${data.aws_ami.ubuntu.name} and ${aws_ami.ubuntu.name}"
#                          ^ defined: 1
#                                                     ^ defined: 5
  vpc_id = data.aws_vpc.default.id
#                       ^ defined: 9
  other  = data.aws_ami.other.id
#                       ^ defined:
  wrong  = data.aws_vpc.ubuntu.id
#                       ^ defined:
  mixed  = data.aws_ami.default.id
#                       ^ defined:
}
