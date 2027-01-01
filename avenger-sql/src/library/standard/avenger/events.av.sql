MODULE avenger.events OPTIONS (description = 'Event payload types for the avenger.events stream.');

CREATE PUBLIC TYPE MouseButton AS 'left' | 'middle' | 'right' | 'back' | 'forward' | 'other';

CREATE PUBLIC TYPE Modifiers AS STRUCT<shift BOOL, alt BOOL, ctrl BOOL, meta BOOL>;

CREATE PUBLIC TYPE PointerButtonEvent AS STRUCT<
  type 'mouse_down' | 'mouse_up' | 'click' | 'double_click',
  button MouseButton,
  px FLOAT64,
  py FLOAT64,
  modifiers Modifiers,
  mark_id STRING,
  mark_type STRING,
  mark_role STRING,
  instance INT64
>;

CREATE PUBLIC TYPE PointerMoveEvent AS STRUCT<
  type 'cursor_moved',
  px FLOAT64,
  py FLOAT64,
  modifiers Modifiers,
  mark_id STRING,
  mark_type STRING,
  mark_role STRING,
  instance INT64
>;

CREATE PUBLIC TYPE PointerEndEvent AS STRUCT<
  type 'cursor_left' | 'mouse_cancel'
>;

CREATE PUBLIC TYPE WheelEvent AS STRUCT<
  type 'mouse_wheel',
  wheel_x FLOAT64,
  wheel_y FLOAT64,
  px FLOAT64,
  py FLOAT64,
  modifiers Modifiers,
  mark_id STRING,
  mark_type STRING,
  mark_role STRING,
  instance INT64
>;

CREATE PUBLIC TYPE KeyEvent AS STRUCT<
  type 'key_press' | 'key_release',
  key STRING,
  modifiers Modifiers,
  focused STRING
>;

CREATE PUBLIC TYPE FocusEvent AS STRUCT<
  type 'focus' | 'blur',
  mark_id STRING,
  focused STRING,
  key STRING
>;

CREATE PUBLIC TYPE ActionEvent AS STRUCT<
  type 'activate' | 'input' | 'submit',
  mark_id STRING
>;

CREATE PUBLIC TYPE PopupEvent AS STRUCT<
  type 'popup_open' | 'popup_close',
  mark_id STRING,
  session STRING
>;

CREATE PUBLIC TYPE ViewportEvent AS STRUCT<
  type 'viewport',
  mark_id STRING,
  settled BOOL
>;

CREATE PUBLIC TYPE ReloadEvent AS STRUCT<
  type 'reload'
>;

CREATE PUBLIC TYPE Event AS
  PointerButtonEvent
  | PointerMoveEvent
  | PointerEndEvent
  | WheelEvent
  | KeyEvent
  | FocusEvent
  | ActionEvent
  | PopupEvent
  | ViewportEvent
  | ReloadEvent;
