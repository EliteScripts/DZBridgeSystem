// @DZBridgeSystem: client + server mod. Contains no hard-coded map, IP or coordinate:
// the server reads $profile:dzbs/server.json. The relay (Pi) drives transfers through
// the files $profile:dzbs/state/{locks,arrivals,homes,occupancy,outbox,refused}.
class CfgPatches
{
    class DZBridgeSystem
    {
        units[] = {"DZBS_Bed", "DZBS_Wreck", "DZBS_SCUD"};
        weapons[] = {};
        requiredVersion = 0.1;
        requiredAddons[] = {"DZ_Data", "DZ_Scripts", "DZ_Structures_Bliss_Underground"};
    };
};

class CfgMods
{
    class DZBridgeSystem
    {
        dir = "DZBridgeSystem";
        name = "DZBridgeSystem";
        author = "EliteScripts";
        version = "0.2.2";
        type = "mod";
        dependencies[] = {"Game", "World", "Mission"};
        class defs
        {
            class gameScriptModule    { value = ""; files[] = {"DZBridgeSystem/scripts/3_Game"}; };
            class worldScriptModule   { value = ""; files[] = {"DZBridgeSystem/scripts/4_World"}; };
            class missionScriptModule { value = ""; files[] = {"DZBridgeSystem/scripts/5_Mission"}; };
        };
    };
};

// "WORLDS" menu: addresses (IP or name, without port) offered to the player, name and description
// of the cluster. Empty in the sources: the packing step fills `[client] ips`,
// `[cluster] hostname` and `[cluster] description` from the cluster's config.
class CfgDZBridgeSystem
{
    ips[] = {};
    name = "";
    description = "";
};

class CfgVehicles
{
    class HouseNoDestruct;
    // Gate objects: static vanilla decor (geometry and collision), placed by the server
    // from dzbs/server.json: one bed per gate (vanilla camp bed, unfolded).
    class DZBS_Bed : HouseNoDestruct
    {
        scope = 1;
        displayName = "Lit";
        model = "\DZ\structures\Furniture\folding_beds\foldingbed_open.p3d";
    };
    // SCUD missile of the game (Nasdara data): inter-map missile.
    class DZBS_SCUD : HouseNoDestruct
    {
        scope = 1;
        displayName = "SCUD";
        model = "\DZ\structures_takistan\Military\RocketBase\SCUDMissile.p3d";
    };
    class DZBS_Wreck : HouseNoDestruct
    {
        scope = 1;
        displayName = "Épave";
        model = "\DZ\structures\Wrecks\Vehicles\Wreck_V3S.p3d";
        // Model doors: fixed, in original position.
        class AnimationSources
        {
            class doors1 { source = "user"; animPeriod = 0.01; initPhase = 0; };
            class doors2 { source = "user"; animPeriod = 0.01; initPhase = 0; };
            class doorstwin1 { source = "user"; animPeriod = 0.01; initPhase = 0; };
            class doors5 { source = "user"; animPeriod = 0.01; initPhase = 0; };
        };
    };

};
