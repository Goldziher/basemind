//! Shell and HCL relations: `source` imports and calls in shell, references and module sources in
//! HCL and Terraform.

use super::l1::extract_l1;
use super::l2::extract_l2;

const SHELL: &str = "#!/usr/bin/env bash\n\
source ./lib.sh\n\
. \"../common/env.sh\"\n\
source \"$ROOT/skipped.sh\"\n\
source \"$DIR\"/skipped_too.sh\n\
\n\
build() {\n  log \"building\"\n}\n\
\n\
build\n";

const TERRAFORM: &str = r#"
variable "region" {
  type = string
}

locals {
  prefix = "app"
}

module "net" {
  source = "./modules/net"
  region = var.region
}

module "registry" {
  source = "terraform-aws-modules/vpc/aws"
}

module "up" {
  source = "../shared/up"
}

data "aws_iam_policy_document" "assume" {}

resource "aws_s3_bucket" "logs" {
  bucket = "${local.prefix}-logs"
  policy = data.aws_iam_policy_document.assume.json
}

output "bucket" {
  value      = aws_s3_bucket.logs.id
  depends_on = [module.net]
}

output "ignored" {
  value = "${each.value}${path.module}${count.index}"
}
"#;

fn callees(lang: &'static str, source: &str) -> Vec<String> {
    let mut names: Vec<String> = extract_l2(lang, source.as_bytes())
        .expect("l2")
        .calls
        .into_iter()
        .map(|c| c.callee)
        .collect();
    names.sort();
    names
}

fn modules(lang: &'static str, source: &str) -> Vec<Option<String>> {
    extract_l1(lang, source.as_bytes())
        .expect("l1")
        .imports
        .into_iter()
        .map(|i| i.module)
        .collect()
}

#[test]
fn shell_source_with_a_literal_path_is_an_import() {
    assert_eq!(
        modules("bash", SHELL),
        [Some("./lib.sh".to_string()), Some("../common/env.sh".to_string())]
    );
}

#[test]
fn shell_commands_are_calls_and_source_is_not() {
    assert_eq!(callees("bash", SHELL), ["build", "log"]);
}

#[test]
fn terraform_module_source_imports_only_a_relative_path() {
    assert_eq!(
        modules("terraform", TERRAFORM),
        [Some("./modules/net".to_string()), Some("../shared/up".to_string())]
    );
}

#[test]
fn terraform_references_are_calls_on_the_declaring_block() {
    assert_eq!(
        callees("terraform", TERRAFORM),
        ["assume", "logs", "net", "prefix", "region"]
    );
}
