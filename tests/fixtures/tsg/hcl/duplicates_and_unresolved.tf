variable "x" {
  type = string
}

variable "x" {
  type = number
}

resource "aws_s3_bucket" "b" {
  bucket = "one"
}

resource "aws_s3_bucket" "b" {
  bucket = "two"
}

locals {
  a = var.x
#         ^ defined: 1, 5
  b = aws_s3_bucket.b.id
#                   ^ defined: 9, 13
  c = var.X
#         ^ defined:
  d = local.zzz
#           ^ defined:
  e = aws_s3_bucket.in_another_file.id
#                   ^ defined:
}
