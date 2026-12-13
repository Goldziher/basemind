require 'forwardable'

Point = Struct.new(:x, :y)
Pair = Data.define(:left, :right)

module Billing
  class Invoice
    include Billing::Auditable
    include Comparable

    attr_reader :total, :currency
    attr_writer :note
    attr_accessor :status

    define_method(:paid?) { status == :paid }
    define_method("overdue?") { status == :overdue }

    def issue
      prepare
      ledger = Ledger.new
      other = Billing::Ledger.new
      total = compute
    end
  end
end
