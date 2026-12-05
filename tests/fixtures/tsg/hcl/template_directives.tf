variable "items" {
  type = list(string)
}

variable "enabled" {
  type = bool
}

variable "region" {
  type = string
}

locals {
  inline = "%{ for item in var.items }${item},%{ endfor }"
#                              ^ defined: 1
#                                       ^ defined: 14
  banner = <<-EOT
    %{ for entry in var.items }
    - ${entry} in ${var.region}
#       ^ defined: 18
#                       ^ defined: 9
    %{ endfor }
    %{ if var.enabled }enabled%{ else }disabled%{ endif }
#             ^ defined: 5
    after: ${entry}
#            ^ defined:
  EOT
}
