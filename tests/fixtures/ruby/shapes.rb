require 'json'
require_relative 'shapes'

module Geometry
  class Shape
    def area
      raise NotImplementedError
    end
  end

  class Circle < Shape
    include Comparable

    def initialize(radius)
      @radius = radius
    end

    def area
      Math::PI * @radius * @radius
    end

    def scaled(factor)
      Circle.new(@radius * factor)
    end

    def describe(shape)
      shape.area
    end
  end

  class Arc < Geometry::Shape
    def area
      Math::PI * 2.0
    end
  end

  module_function

  def make(radius)
    Circle.new(radius)
  end
end
