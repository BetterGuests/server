use super::domain::string_type;

string_type!(Amenity);

macro_rules! amenities {
    ($($name:ident = $value:literal),+ $(,)?) => {
        impl Amenity {
            $(pub const $name: Self = Self::fixed($value);)+

            pub const CURRENT: &'static [Self] = &[$(Self::$name),+];
        }
    };
}

amenities!(
    BBQ_AREA = "bbq_area",
    FREE_PARKING = "free_parking",
    OUTDOOR_KITCHEN = "outdoor_kitchen",
    WASHER = "washer",
    DRYER = "dryer",
    CARBON_MONOXIDE_DETECTOR = "carbon_monoxide_detector",
    FIRE_EXTINGUISHER = "fire_extinguisher",
    FIRST_AID_KIT = "first_aid_kit",
    CLEANING_SUPPLIES = "cleaning_supplies",
    DISHWASHER = "dishwasher",
    STREET_PARKING = "street_parking",
    HAIR_DRYER = "hair_dryer",
    HOT_WATER = "hot_water",
    AIR_CONDITIONING = "air_conditioning",
    BATHTUB = "bathtub",
    SHOWER_GEL = "shower_gel",
    BODY_SOAP = "body_soap",
    BATH_LINENS = "bath_linens",
    CONDITIONER = "conditioner",
    SHAMPOO = "shampoo",
    BBQ_UTENSILS = "bbq_utensils",
    FIRE_PIT = "fire_pit",
    OUTDOOR_SEATING = "outdoor_seating",
    PATIO = "patio",
    BAKING_SHEET = "baking_sheet",
    BLENDER = "blender",
    COFFEE = "coffee",
    COFFEE_MAKER = "coffee_maker",
    COOKING_BASICS = "cooking_basics",
    DISHES = "dishes",
    FREEZER = "freezer",
    ICE_MAKER = "ice_maker",
    KETTLE = "kettle",
    KITCHEN = "kitchen",
    MICROWAVE = "microwave",
    MINI_FRIDGE = "mini_fridge",
    OVEN = "oven",
    FRIDGE = "fridge",
    STOVE = "stove",
    TOASTER = "toaster",
    WINE_GLASSES = "wine_glasses",
    BOARD_GAMES = "board_games",
    CEILING_FAN = "ceiling_fan",
    HEATING = "heating",
    FIREPLACE = "fireplace",
    TV = "tv",
    DEDICATED_WORKSPACE = "dedicated_workspace",
    DINING_TABLE = "dining_table",
    HIGH_CHAIR = "high_chair",
    GARAGE = "garage",
    GARDEN = "garden",
    HOT_TUB = "hot_tub",
    OUTDOOR_POOL = "outdoor_pool",
    WIFI = "wifi",
    LONG_TERM_STAYS_ALLOWED = "long_term_stays_allowed",
    SMOKE_DETECTOR = "smoke_detector",
    IRON = "iron",
    LAUNDROMAT_NEARBY = "laundromat_nearby",
    LUGGAGE_DROP_OFF_ALLOWED = "luggage_drop_off_allowed",
    WHEELCHAIR_ACCESSIBLE = "wheelchair_accessible",
    BED_LINENS = "bed_linens",
    SAFE = "safe",
    CLOSET = "closet",
    EXTRA_PILLOWS = "extra_pillows",
    HANGERS = "hangers",
);
