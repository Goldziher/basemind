# --- path: tools/defs.bzl ---
def my_macro(name):
    native.cc_library(name = name)

def _private_macro(name):
    pass

PUBLIC = 1
_HIDDEN = 2

# --- path: app/local.bzl ---
def helper_fn(name):
    pass

# --- path: app/BUILD ---
load("//tools:defs.bzl", "my_macro", "_private_macro", renamed = "PUBLIC")
load(":local.bzl", "helper_fn")
load("//tools:missing.bzl", "gone")
load("@rules_cc//cc:defs.bzl", "cc_library")

my_macro(name = "app")
#^ defined: 2, 16
_private_macro(name = "private")
#^ defined: 16
value = renamed
#       ^ defined: 8, 16
helper_fn(name = "helper")
#^ defined: 12, 17
gone(name = "gone")
#^ defined: 18
cc_library(name = "external")
#^ defined: 19

# --- path: lib/BUILD ---
load("//tools:defs.bzl", "my_macro")

my_macro(name = "lib")
#^ defined: 2, 35
