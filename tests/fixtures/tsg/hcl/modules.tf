variable "cidr" {
  type = string
}

variable "network" {
  type = string
}

module "network" {
  source = "./modules/network"
  cidr   = var.cidr
#              ^ defined: 1
  label  = var.network
#              ^ defined: 5
}

module "app" {
  source     = "./modules/app"
  vpc_id     = module.network.vpc_id
#                     ^ defined: 9
  subnets    = module.network.private_subnets[*]
#                     ^ defined: 9
  depends_on = [module.network]
#                      ^ defined: 9
}

output "app_url" {
  value = module.app.url
#                ^ defined: 17
}

output "missing" {
  value = module.gone.url
#                ^ defined:
}

output network {
  value = "${module.app.url}/${var.network}"
#                   ^ defined: 17
#                                  ^ defined: 5
}
