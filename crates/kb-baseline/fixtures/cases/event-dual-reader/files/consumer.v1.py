def handle_order_created(payload):
    # Accept both spellings while producers migrate to order_id.
    order_id = payload.get("order_id", payload.get("orderId"))
    return {"order": order_id, "total": payload["total"]}
