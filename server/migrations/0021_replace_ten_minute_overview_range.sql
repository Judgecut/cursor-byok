UPDATE service_settings
SET value_json = json_set(value_json, '$.overview_range_preset', 'hour')
WHERE setting_key = 'interface_settings'
  AND CASE WHEN json_valid(value_json) THEN json_extract(value_json, '$.overview_range_preset') END = 'ten-minutes';
