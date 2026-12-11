local json = require("cjson")
local shapes = require "geometry.shapes"
local util = require([[geometry.util]])

local M = {}

function M.area(shape)
  return shape.radius * shape.radius
end

function M:scaled(factor)
  return factor
end

local function helper(x)
  return x
end

M.double = function(x)
  return helper(x) * 2
end

local registry = {
  inline = function()
    return 1
  end,
}

local dynamic = "geometry.dynamic"
require(dynamic)

return M
