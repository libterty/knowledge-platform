def handle_order_created(payload):
    # Accept both spellings while producers migrate to order_id.
    order_id = payload.get("order_id", payload.get("orderId"))
    if order_id is None:
        raise ValueError("order.created without an order id")
    return {"order": order_id, "total": payload["total"]}
