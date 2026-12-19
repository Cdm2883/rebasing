import { Popup, type PopupProps } from "./Popup";

/** A picker list or menu in a popup; the phone layout is gone, so this is the desktop popup. */
export function PickerPopup(props: PopupProps & { phoneView?: "page" | "detail" | "actions" }) {
  const { phoneView: _phoneView, ...popup } = props;
  return <Popup {...popup} />;
}
