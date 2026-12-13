module Billing
  RATE = 2

  class Invoice
    LIMIT = RATE * 10
          # ^ defined: 2

    def total
      LIMIT + Billing::RATE
    # ^ defined: 5
            # ^ defined: 1
                     # ^ defined: 2
    end
  end

  class Receipt < Invoice
                # ^ defined: 4
    def cap
      LIMIT
    # ^ defined: 5
    end
  end
end

class Billing::Plan
    # ^ defined: 1
  def invoice
    Invoice.new
  # ^ defined:
  end
end

Latest = Billing::Invoice
       # ^ defined: 1
                # ^ defined: 4
