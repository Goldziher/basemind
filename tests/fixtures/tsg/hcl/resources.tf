resource "aws_s3_bucket" "logs" {
  bucket = "logs"
}

resource aws_s3_bucket data_lake {
  bucket = "lake"
}

resource "aws_s3_bucket_policy" "logs" {
  bucket     = aws_s3_bucket.logs.id
#                            ^ defined: 1
  depends_on = [aws_s3_bucket.data_lake, aws_s3_bucket.logs]
#                             ^ defined: 5
#                                                      ^ defined: 1
}

resource "aws_instance" "web" {
  count = 2
  ami   = "ami-0"
  lifecycle {
    replace_triggered_by = [aws_s3_bucket_policy.logs]
#                                                ^ defined: 9
  }
}

resource "aws_lb_target_group_attachment" "web" {
  target_id = aws_instance.web[0].id
#                          ^ defined: 17
  full      = aws_instance.web[*].id
#                          ^ defined: 17
  attr      = aws_instance.web.*.id
#                          ^ defined: 17
  legacy    = aws_instance.web.0.id
#                          ^ defined: 17
  sibling   = aws_lb_target_group_attachment.web.id
#                                            ^ defined: 26
  absent    = aws_instance.nothing.id
#                          ^ defined:
  wrong     = aws_s3_bucket.web.id
#                           ^ defined:
}
