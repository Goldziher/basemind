module Auditable
  def audit
    log
  # ^ defined: 7
  end

  def log; end
end

class Order
  include Auditable
        # ^ defined: 1
  attr_accessor :status

  def self.build
    new.tap(&:save)
  # ^ defined:
  end

  def save
    audit
  # ^ defined: 2
    self.status = :saved
       # ^ defined: 13
    helper
  # ^ defined: 29
  end

  def helper; end

  class << self
    def parse(text)
      build
    # ^ defined: 15
    end
  end
end
