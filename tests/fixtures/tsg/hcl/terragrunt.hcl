include "root" {
  path = find_in_parent_folders()
}

dependency "vpc" {
  config_path = "../vpc"
}

locals {
  env  = "prod"
  name = "svc-${local.env}"
#                     ^ defined: 10
}

inputs = {
  vpc_id = dependency.vpc.outputs.vpc_id
#                     ^ defined: 5
  env    = local.env
#                ^ defined: 10
  name   = local.name
#                ^ defined: 11
  region = include.root.locals.region
#                  ^ defined: 1
  other  = dependency.gone.outputs.id
#                     ^ defined:
}
